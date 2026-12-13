//! Link in bio: a public mobile page per set at `/l/<handle>` (the web app), with buttons the
//! team edits. Members read, owners and admins write (session only). The public page and its
//! redirect take no sign-in; a click is one counter bump and keeps nothing about the visitor.
use std::collections::HashSet;

use axum::{
    extract::{rejection::QueryRejection, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset};
use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, FromQueryResult, SqlErr, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use socialreins_core::{bio, team::SLUG_WINDOW_DAYS};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    auth::{internal, Body, FromWeb},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::{rate_limit::ClientIp, state::AppState};

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn invalid(field: &str) -> Response {
    let body = serde_json::json!({"error": "invalid_bio", "field": field});
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

#[derive(Serialize, ToSchema, FromQueryResult)]
pub struct BioLink {
    pub id: Uuid,
    pub label: String,
    /// A public `https` link.
    pub url: String,
    /// A picture for the button (a public `https` link), or `null`.
    pub image_url: Option<String>,
    /// A button that is off stays in the editor and is not on the public page.
    pub enabled: bool,
    /// Visits through the page's redirect, all time. A count only: nothing about who.
    pub clicks: i64,
}

#[derive(Serialize, ToSchema)]
pub struct BioPage {
    pub social_set_id: Uuid,
    /// The page's address, `/l/<handle>`.
    pub handle: String,
    /// The brand name shown on top.
    pub title: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    /// Off until the team turns it on: the public page is `404` while it is off.
    pub enabled: bool,
    /// In the order they show.
    pub links: Vec<BioLink>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(FromQueryResult)]
struct PageRow {
    id: Uuid,
    social_set_id: Uuid,
    handle: String,
    title: String,
    bio: String,
    avatar_url: Option<String>,
    enabled: bool,
    updated_at: DateTime<FixedOffset>,
}

const PAGE_COLS: &str = "id, social_set_id, handle, title, bio, avatar_url, enabled, updated_at";

fn sql(text: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

/// The set a call is about: the one named (a live set of the team) or the team's default set.
async fn set_of(
    db: &impl ConnectionTrait,
    team: Uuid,
    named: Option<Uuid>,
) -> Result<Option<Uuid>, DbErr> {
    let stmt = match named {
        Some(id) => sql(
            "SELECT id FROM social_sets WHERE id = $1 AND team_id = $2 AND deleted_at IS NULL",
            vec![id.into(), team.into()],
        ),
        None => sql(
            "SELECT id FROM social_sets WHERE team_id = $1 AND is_default AND deleted_at IS NULL",
            vec![team.into()],
        ),
    };
    let row = db.query_one_raw(stmt).await?;
    row.map(|r| r.try_get("", "id")).transpose()
}

async fn load(db: &impl ConnectionTrait, team: Uuid, set: Uuid) -> Result<Option<BioPage>, DbErr> {
    let q = format!("SELECT {PAGE_COLS} FROM bio_pages WHERE team_id = $1 AND social_set_id = $2");
    let Some(p) = PageRow::find_by_statement(sql(&q, vec![team.into(), set.into()]))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let q = "SELECT id, label, url, image_url, enabled, clicks FROM bio_links \
             WHERE page_id = $1 ORDER BY position, created_at";
    let links = BioLink::find_by_statement(sql(q, vec![p.id.into()]))
        .all(db)
        .await?;
    Ok(Some(BioPage {
        social_set_id: p.social_set_id,
        handle: p.handle,
        title: p.title,
        bio: p.bio,
        avatar_url: p.avatar_url,
        enabled: p.enabled,
        links,
        updated_at: p.updated_at,
    }))
}

#[derive(Deserialize, IntoParams)]
pub struct SetQuery {
    /// The set whose page it is; absent: the team's default set.
    pub social_set_id: Option<Uuid>,
}

/// The page of a set with its buttons and their click counts, or `null` before one is made.
/// Every member.
#[utoipa::path(get, path = "/bio", tag = "bio", params(SetQuery),
    responses((status = 200, body = Option<BioPage>), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show(
    State(app): State<AppState>,
    t: InTeam,
    q: Result<Query<SetQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        let Some(set) = set_of(&app.db, t.team.id, q.social_set_id).await? else {
            return Ok(None);
        };
        load(&app.db, t.team.id, set).await.map(Some)
    };
    match found.await {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) if q.social_set_id.is_some() => reply(StatusCode::NOT_FOUND, "not_found"),
        Ok(None) => Json(Option::<BioPage>::None).into_response(),
        Err(e) => internal(e, "bio show"),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct BioLinkInput {
    /// A button already on the page keeps its count when its `id` is sent back; any other id,
    /// or none, makes a new one.
    pub id: Option<Uuid>,
    /// 1 to 80 characters on one line.
    pub label: String,
    /// A public `https` link of at most 2048 bytes: not `http`, not an address, not `localhost`.
    pub url: String,
    pub image_url: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
pub struct BioInput {
    /// A live set of the team; absent: its default set.
    pub social_set_id: Option<Uuid>,
    /// The address, 3 to 32 of `a-z`, `0-9` and `-`, saved in lower case. A reserved or blocked
    /// word is `422 invalid_handle` (`reason`: `reserved`, `length`, `characters`, `blocked`);
    /// one another page has is `409 handle_taken`.
    pub handle: String,
    /// The brand name, 1 to 80 characters on one line.
    pub title: String,
    /// A line or two about the brand, up to 300 characters.
    #[serde(default)]
    pub bio: String,
    /// A public `https` picture.
    pub avatar_url: Option<String>,
    /// `true` puts the page on the web.
    #[serde(default)]
    pub enabled: bool,
    /// At most 30, in the order they show. The whole list is replaced: a button left out is
    /// deleted with its count.
    #[serde(default)]
    pub links: Vec<BioLinkInput>,
}

/// A button as saved: its id (when it has one), label, link, picture and switch.
type Button = (Option<Uuid>, String, String, Option<String>, bool);

/// What a valid input is saved as.
struct Clean {
    handle: String,
    title: String,
    bio: String,
    avatar: Option<String>,
    links: Vec<Button>,
}

#[allow(clippy::result_large_err)]
fn picture(url: &Option<String>, field: &str) -> Result<Option<String>, Response> {
    match url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        None => Ok(None),
        Some(u) if bio::public_https(u) => Ok(Some(u.to_owned())),
        Some(_) => Err(invalid(field)),
    }
}

#[allow(clippy::result_large_err)]
fn clean(input: &BioInput) -> Result<Clean, Response> {
    let handle = bio::handle(&input.handle).map_err(|reason| {
        let body = serde_json::json!({"error": "invalid_handle", "reason": reason});
        (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
    })?;
    let title = bio::line(&input.title, bio::MAX_TITLE, false).ok_or_else(|| invalid("title"))?;
    let about = bio::about(&input.bio).ok_or_else(|| invalid("bio"))?;
    let avatar = picture(&input.avatar_url, "avatar_url")?;
    if input.links.len() > bio::MAX_LINKS {
        return Err(invalid("links"));
    }
    let mut seen = HashSet::new();
    let mut links = Vec::new();
    for (i, l) in input.links.iter().enumerate() {
        let at = |f: &str| format!("links.{}.{f}", i + 1);
        if l.id.is_some_and(|id| !seen.insert(id)) {
            return Err(invalid(&at("id")));
        }
        let label =
            bio::line(&l.label, bio::MAX_LABEL, false).ok_or_else(|| invalid(&at("label")))?;
        let url = l.url.trim();
        if !bio::public_https(url) {
            return Err(invalid(&at("url")));
        }
        let image = picture(&l.image_url, &at("image_url"))?;
        links.push((l.id, label, url.to_owned(), image, l.enabled));
    }
    Ok(Clean {
        handle,
        title,
        bio: about,
        avatar,
        links,
    })
}

/// A page that has been off this long loses its handle to anyone who asks for it.
const STALE_DAYS: i32 = 90;

/// Makes or replaces a set's page, with its whole list of buttons. Owners and admins.
#[utoipa::path(put, path = "/bio", tag = "bio", request_body = BioInput,
    responses((status = 200, body = BioPage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Error)))]
async fn save(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<BioInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let clean = match clean(&input) {
        Ok(c) => c,
        Err(res) => return res,
    };
    let saved = async {
        let Some(set) = set_of(&app.db, t.team.id, input.social_set_id).await? else {
            return Ok(Err(reply(StatusCode::NOT_FOUND, "not_found")));
        };
        let txn = app.db.begin().await?;
        // A page another team left off for STALE_DAYS gives its handle up to a new claim (the
        // trigger's history row, made in this very transaction, is dropped: it holds nothing back).
        let stale = sql(
            "DELETE FROM bio_pages WHERE handle = $1 AND team_id <> $2 AND NOT enabled \
             AND updated_at < now() - make_interval(days => $3::int)",
            vec![
                clean.handle.clone().into(),
                t.team.id.into(),
                STALE_DAYS.into(),
            ],
        );
        if txn.execute_raw(stale).await?.rows_affected() > 0 {
            let drop = sql(
                "DELETE FROM bio_handle_history WHERE handle = $1 AND released_at = now()",
                vec![clean.handle.clone().into()],
            );
            txn.execute_raw(drop).await?;
        }
        // A handle another team gave up lately is still theirs, so a link already shared never
        // opens a stranger's page.
        let reserved = sql(
            "SELECT 1 FROM bio_handle_history WHERE handle = $1 AND team_id <> $2 \
             AND released_at > now() - make_interval(days => $3::int) LIMIT 1",
            vec![
                clean.handle.clone().into(),
                t.team.id.into(),
                (SLUG_WINDOW_DAYS as i32).into(),
            ],
        );
        if txn.query_one_raw(reserved).await?.is_some() {
            return Ok(Err(reply(StatusCode::CONFLICT, "handle_taken")));
        }
        let held = sql(
            "SELECT id FROM bio_pages WHERE social_set_id = $1 FOR UPDATE",
            vec![set.into()],
        );
        let page: Uuid = match txn.query_one_raw(held).await? {
            Some(r) => r.try_get("", "id")?,
            None => Uuid::now_v7(),
        };
        let upsert = sql(
            "INSERT INTO bio_pages (id, team_id, social_set_id, handle, title, bio, avatar_url, enabled) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (social_set_id) DO UPDATE SET handle = $4, title = $5, bio = $6, \
             avatar_url = $7, enabled = $8, updated_at = now()",
            vec![
                page.into(),
                t.team.id.into(),
                set.into(),
                clean.handle.clone().into(),
                clean.title.clone().into(),
                clean.bio.clone().into(),
                clean.avatar.clone().into(),
                input.enabled.into(),
            ],
        );
        if let Err(e) = txn.execute_raw(upsert).await {
            return match e.sql_err() {
                Some(SqlErr::UniqueConstraintViolation(_)) => {
                    Ok(Err(reply(StatusCode::CONFLICT, "handle_taken")))
                }
                _ => Err(e),
            };
        }
        let mut keep = Vec::new();
        for (i, (id, label, url, image, enabled)) in clean.links.iter().enumerate() {
            let position = i as i32 + 1;
            let row = id.unwrap_or_else(Uuid::now_v7);
            let write = sql(
                "INSERT INTO bio_links (id, page_id, position, label, url, image_url, enabled) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (id) DO UPDATE SET position = $3, label = $4, url = $5, \
                 image_url = $6, enabled = $7, updated_at = now() WHERE bio_links.page_id = $2",
                vec![
                    row.into(),
                    page.into(),
                    position.into(),
                    label.clone().into(),
                    url.clone().into(),
                    image.clone().into(),
                    (*enabled).into(),
                ],
            );
            // An id that is another page's makes no new row: the guard in the conflict skips it.
            if txn.execute_raw(write).await?.rows_affected() == 0 {
                return Ok(Err(invalid(&format!("links.{}.id", i + 1))));
            }
            keep.push(row);
        }
        let prune = sql(
            "DELETE FROM bio_links WHERE page_id = $1 AND id <> ALL($2)",
            vec![page.into(), keep.into()],
        );
        txn.execute_raw(prune).await?;
        let page = load(&txn, t.team.id, set).await?;
        txn.commit().await?;
        Ok(Ok(page))
    };
    match saved.await {
        Ok(Ok(Some(page))) => Json(page).into_response(),
        Ok(Ok(None)) => reply(StatusCode::NOT_FOUND, "not_found"),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "bio save"),
    }
}

/// Takes the page of a set down for good: its address is free again and its counts are gone.
/// Owners and admins.
#[utoipa::path(delete, path = "/bio", tag = "bio", params(SetQuery),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn remove(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    q: Result<Query<SetQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let gone = async {
        let Some(set) = set_of(&app.db, t.team.id, q.social_set_id).await? else {
            return Ok(false);
        };
        let del = sql(
            "DELETE FROM bio_pages WHERE team_id = $1 AND social_set_id = $2",
            vec![t.team.id.into(), set.into()],
        );
        Ok::<_, DbErr>(app.db.execute_raw(del).await?.rows_affected() > 0)
    };
    match gone.await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "bio remove"),
    }
}

#[derive(Serialize, ToSchema, FromQueryResult)]
pub struct PublicLink {
    pub id: Uuid,
    pub label: String,
    /// Where the button goes. The page links to the redirect (`/public/bio/{handle}/go/{id}`)
    /// so the visit is counted, and shows this only as the destination's name.
    pub url: String,
    pub image_url: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct PublicBio {
    pub handle: String,
    pub title: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    /// The buttons that are on, in order.
    pub links: Vec<PublicLink>,
}

/// A handle as the path says it: lower case, and never longer than one can be.
fn handle_in(path: &str) -> Option<String> {
    let h = path.to_ascii_lowercase();
    (h.len() <= 32).then_some(h)
}

/// Where a handle renamed within `SLUG_WINDOW_DAYS` leads now: the live page at the end of the
/// renames (at most 5 steps), if there is one.
async fn moved(db: &impl ConnectionTrait, handle: &str) -> Result<Option<String>, DbErr> {
    let mut at = handle.to_owned();
    for _ in 0..5 {
        let q =
            "SELECT moved_to FROM bio_handle_history WHERE handle = $1 AND moved_to IS NOT NULL \
                 AND released_at > now() - make_interval(days => $2::int) \
                 ORDER BY released_at DESC LIMIT 1";
        let values = vec![at.clone().into(), (SLUG_WINDOW_DAYS as i32).into()];
        let Some(row) = db.query_one_raw(sql(q, values)).await? else {
            return Ok(None);
        };
        at = row.try_get("", "moved_to")?;
        let q = "SELECT 1 FROM bio_pages p JOIN social_sets s ON s.id = p.social_set_id \
                 WHERE p.handle = $1 AND p.enabled AND s.deleted_at IS NULL";
        if db
            .query_one_raw(sql(q, vec![at.clone().into()]))
            .await?
            .is_some()
        {
            return Ok(Some(at));
        }
    }
    Ok(None)
}

/// The public page: `404` while it is off, unknown, or its set is deleted. No sign-in; limited
/// per IP.
#[utoipa::path(get, path = "/public/bio/{handle}", tag = "bio",
    params(("handle" = String, Path)),
    responses((status = 200, body = PublicBio,
            headers(("Cache-Control" = String, description = "`public, max-age=60`"))),
        (status = 404, body = Error), (status = 429, body = Error)))]
async fn public(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Response {
    // The web server reads from one address for every visitor: it is counted by its key, not its IP.
    if !app.is_web_server(&headers) && !app.page_limiter.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(handle) = handle_in(&handle) else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let found = async {
        let q = "SELECT p.id, p.handle, p.title, p.bio, p.avatar_url FROM bio_pages p \
                 JOIN social_sets s ON s.id = p.social_set_id \
                 WHERE p.handle = $1 AND p.enabled AND s.deleted_at IS NULL";
        let Some(row) = app
            .db
            .query_one_raw(sql(q, vec![handle.clone().into()]))
            .await?
        else {
            return Ok(None);
        };
        let id: Uuid = row.try_get("", "id")?;
        let q = "SELECT id, label, url, image_url FROM bio_links \
                 WHERE page_id = $1 AND enabled ORDER BY position, created_at";
        let links = PublicLink::find_by_statement(sql(q, vec![id.into()]))
            .all(&app.db)
            .await?;
        Ok::<_, DbErr>(Some(PublicBio {
            handle: row.try_get("", "handle")?,
            title: row.try_get("", "title")?,
            bio: row.try_get("", "bio")?,
            avatar_url: row.try_get("", "avatar_url")?,
            links,
        }))
    };
    match found.await {
        Ok(Some(page)) => {
            let mut res = Json(page).into_response();
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=60"),
            );
            res
        }
        Ok(None) => match moved(&app.db, &handle).await {
            Ok(Some(to)) => (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "not_found", "moved_to": to})),
            )
                .into_response(),
            Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
            Err(e) => internal(e, "bio moved"),
        },
        Err(e) => internal(e, "bio public"),
    }
}

/// Counts a visit and sends the visitor to the button's link (`302`). Nothing but the counter
/// changes: no address, agent or time is kept. `404` for a button or page that is off, `429`
/// past 60 a minute for an address.
#[utoipa::path(get, path = "/public/bio/{handle}/go/{link}", tag = "bio",
    params(("handle" = String, Path), ("link" = Uuid, Path)),
    responses((status = 302, headers(("Location" = String, description = "The button's link"))),
        (status = 404, body = Error), (status = 429, body = Error)))]
async fn go(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    method: Method,
    headers: HeaderMap,
    Path((handle, link)): Path<(String, Uuid)>,
) -> Response {
    if !app.bio_go_limiter.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(handle) = handle_in(&handle) else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    // The count and the destination in one statement: a button turned off a moment ago is not
    // counted, and the link sent is the one that was counted.
    // Only a person's GET counts: a HEAD, a crawler and a chat app's link preview are sent on
    // without a count (the page's own `GET` of a pasted link would otherwise add one each).
    let counts = method == Method::GET
        && bio::is_visit(
            headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok()),
        );
    let q = if counts {
        "UPDATE bio_links l SET clicks = l.clicks + 1 FROM bio_pages p, social_sets s \
         WHERE l.id = $2 AND l.page_id = p.id AND p.handle = $1 AND p.enabled AND l.enabled \
         AND s.id = p.social_set_id AND s.deleted_at IS NULL RETURNING l.url"
    } else {
        "SELECT l.url FROM bio_links l, bio_pages p, social_sets s \
         WHERE l.id = $2 AND l.page_id = p.id AND p.handle = $1 AND p.enabled AND l.enabled \
         AND s.id = p.social_set_id AND s.deleted_at IS NULL"
    };
    let row = app
        .db
        .query_one_raw(sql(q, vec![handle.into(), link.into()]))
        .await;
    let url = match row {
        Ok(Some(r)) => r.try_get::<String>("", "url"),
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "bio go"),
    };
    // Checked again on the way out: only a public https link is ever a Location.
    let Ok(url) = url else {
        return internal("unreadable link", "bio go");
    };
    let Ok(location) = HeaderValue::from_str(&url) else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    if !bio::public_https(&url) {
        return reply(StatusCode::NOT_FOUND, "not_found");
    }
    let mut res = StatusCode::FOUND.into_response();
    let h = res.headers_mut();
    h.insert(header::LOCATION, location);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        "x-robots-tag",
        HeaderValue::from_static("noindex, nofollow"),
    );
    res
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(show, save, remove))
        .routes(routes!(public))
        .routes(routes!(go))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::get("/v1/public/bio/{handle}", V1, public),
        Route::get("/v1/public/bio/{handle}/go/{link}", V1, go),
        Route::get("/v1/bio", V1, show),
        Route::put("/v1/bio", V1, save),
        Route::delete("/v1/bio", V1, remove),
    ]
}
