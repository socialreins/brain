//! Link in bio: a public mobile page per set at `/l/<handle>` (the web app), with buttons the
//! team edits. Members read, owners and admins write (session only). The public page and its
//! redirect take no sign-in; a click is one counter bump and keeps nothing about the visitor.

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, TransactionTrait};
use crate::database::{FromQueryResult, SqlErr};
use axum::{
    extract::{rejection::QueryRejection, Path, Query},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset};
use socialreins_core::{bio, team::SLUG_WINDOW_DAYS};
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::pages::{checked_report, mail_report, Reported};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::bio::{BioInput, SetQuery};
use crate::http::requests::pages::NewReport;
use crate::http::requests::Invalid;
use crate::http::resources::bio::{BioLink, BioPage, PublicBio, PublicLink, PublicPost};
use crate::http::resources::waitlist::Error;
use crate::services::rate_limit::ClientIp;
use crate::state::AppState;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn invalid(field: &str) -> Response {
    Invalid::at("invalid_bio", field.to_owned()).into_response()
}

struct PageRow {
    id: Uuid,
    social_set_id: Uuid,
    handle: String,
    title: String,
    bio: String,
    avatar_url: Option<String>,
    enabled: bool,
    taken_down: bool,
    latest_posts: bool,
    updated_at: DateTime<FixedOffset>,
}

crate::database::from_query_result!(PageRow: id, social_set_id, handle, title, bio, avatar_url, enabled, taken_down, latest_posts, updated_at);

const PAGE_COLS: &str = "id, social_set_id, handle, title, bio, avatar_url, enabled, \
    taken_down_at IS NOT NULL AS taken_down, latest_posts, updated_at";

fn sql(text: &str, values: Vec<crate::database::Value>) -> Statement {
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
        taken_down: p.taken_down,
        latest_posts: p.latest_posts,
        links,
        updated_at: p.updated_at,
    }))
}

/// The page of a set with its buttons and their click counts, or `null` before one is made.
/// Every member.
#[utoipa::path(get, path = "/bio", tag = "bio", params(SetQuery),
    responses((status = 200, body = Option<BioPage>), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show(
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

/// A page that has been off this long loses its handle to anyone who asks for it.
const STALE_DAYS: i32 = 90;

/// Makes or replaces a set's page, with its whole list of buttons. Owners and admins.
#[utoipa::path(put, path = "/bio", tag = "bio", request_body = BioInput,
    responses((status = 200, body = BioPage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Error)))]
pub async fn save(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<BioInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let clean = match input.validated() {
        Ok(c) => c,
        Err(invalid) => return invalid.into_response(),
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
            "INSERT INTO bio_pages (id, team_id, social_set_id, handle, title, bio, avatar_url, enabled, \
             latest_posts) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, COALESCE($9::bool, false)) \
             ON CONFLICT (social_set_id) DO UPDATE SET handle = $4, title = $5, bio = $6, \
             avatar_url = $7, enabled = $8, \
             latest_posts = COALESCE($9::bool, bio_pages.latest_posts), updated_at = now()",
            vec![
                page.into(),
                t.team.id.into(),
                set.into(),
                clean.handle.clone().into(),
                clean.title.clone().into(),
                clean.bio.clone().into(),
                clean.avatar.clone().into(),
                input.enabled.into(),
                input.latest_posts.into(),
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
/// Owners and admins. `409 taken_down` while an admin of the server has it down, so the same page
/// cannot be made again.
#[utoipa::path(delete, path = "/bio", tag = "bio", params(SetQuery),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn remove(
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
            return Ok(Some(StatusCode::NOT_FOUND));
        };
        let del = sql(
            "DELETE FROM bio_pages WHERE team_id = $1 AND social_set_id = $2 \
             AND taken_down_at IS NULL",
            vec![t.team.id.into(), set.into()],
        );
        if app.db.execute_raw(del).await?.rows_affected() > 0 {
            return Ok(None);
        }
        let left = load(&app.db, t.team.id, set).await?;
        Ok::<_, DbErr>(Some(match left {
            Some(_) => StatusCode::CONFLICT,
            None => StatusCode::NOT_FOUND,
        }))
    };
    match gone.await {
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(StatusCode::CONFLICT)) => reply(StatusCode::CONFLICT, "taken_down"),
        Ok(Some(_)) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "bio remove"),
    }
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
                 WHERE p.handle = $1 AND p.enabled AND p.taken_down_at IS NULL \
                 AND s.deleted_at IS NULL";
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

/// How many posts a page lists, and how much of each one's text.
const LATEST: i32 = 6;
const LATEST_CHARS: usize = 140;

/// The first line of a post with text in it, cut to `LATEST_CHARS`.
fn first_line(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= LATEST_CHARS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(LATEST_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// A set's latest published posts. One for the posts of a group, whichever network took it last.
/// Left out: a TikTok or YouTube post its author did not make public, one the network keeps more
/// private than asked, and Telegram, whose channel may be private.
async fn latest(db: &impl ConnectionTrait, set: Uuid) -> Result<Vec<PublicPost>, DbErr> {
    let q = "SELECT * FROM (SELECT DISTINCT ON (COALESCE(p.group_id, p.id)) p.platform, p.body, \
             CASE WHEN p.media->>0 ~* '^https://[^?#]+[.](jpe?g|png|webp|gif)$' \
             THEN p.media->>0 END AS image_url, t.remote_url, t.published_at \
             FROM posts p JOIN post_targets t ON t.post_id = p.id \
             WHERE p.social_set_id = $1 AND p.status <> 'deleted' AND t.status = 'published' \
             AND t.remote_url LIKE 'https://%' AND t.published_at IS NOT NULL \
             AND t.visibility_note IS NULL AND p.platform <> 'telegram' \
             AND t.share IS DISTINCT FROM 'repost' \
             AND (p.platform <> 'tiktok' OR p.tiktok->>'privacy_level' = 'PUBLIC_TO_EVERYONE') \
             AND (p.platform <> 'youtube' OR p.youtube->>'privacy' = 'public') \
             ORDER BY COALESCE(p.group_id, p.id), t.published_at DESC) latest \
             ORDER BY published_at DESC LIMIT $2";
    let rows = db
        .query_all_raw(sql(q, vec![set.into(), LATEST.into()]))
        .await?;
    rows.iter()
        .map(|r| {
            Ok(PublicPost {
                platform: r.try_get("", "platform")?,
                url: r.try_get("", "remote_url")?,
                text: first_line(&socialreins_core::post::without_mentions(
                    &r.try_get::<String>("", "body")?,
                )),
                image_url: r.try_get("", "image_url")?,
                published_at: r.try_get("", "published_at")?,
            })
        })
        .collect()
}

/// The public page: `404` while it is off, taken down by an admin, unknown, or its set is
/// deleted. No sign-in; limited per IP.
#[utoipa::path(get, path = "/public/bio/{handle}", tag = "bio",
    params(("handle" = String, Path)),
    responses((status = 200, body = PublicBio,
            headers(("Cache-Control" = String, description = "`public, max-age=60`"))),
        (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn public(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Response {
    // The web server reads from one address for every visitor: it is counted by its key, not its IP.
    if !app.site.is_web_server(&headers) && !app.limiters.page.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(handle) = handle_in(&handle) else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let found = async {
        let q = "SELECT p.id, p.handle, p.title, p.bio, p.avatar_url, p.social_set_id, \
                 p.latest_posts FROM bio_pages p \
                 JOIN social_sets s ON s.id = p.social_set_id \
                 WHERE p.handle = $1 AND p.enabled AND p.taken_down_at IS NULL \
                 AND s.deleted_at IS NULL";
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
        let posts = if row.try_get("", "latest_posts")? {
            latest(&app.db, row.try_get("", "social_set_id")?).await?
        } else {
            Vec::new()
        };
        Ok::<_, DbErr>(Some(PublicBio {
            handle: row.try_get("", "handle")?,
            title: row.try_get("", "title")?,
            bio: row.try_get("", "bio")?,
            avatar_url: row.try_get("", "avatar_url")?,
            links,
            posts,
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
pub async fn go(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    method: Method,
    headers: HeaderMap,
    Path((handle, link)): Path<(String, Uuid)>,
) -> Response {
    if !app.limiters.bio_go.allow(&app.db, ip).await {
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
         AND p.taken_down_at IS NULL AND s.id = p.social_set_id AND s.deleted_at IS NULL RETURNING l.url"
    } else {
        "SELECT l.url FROM bio_links l, bio_pages p, social_sets s \
         WHERE l.id = $2 AND l.page_id = p.id AND p.handle = $1 AND p.enabled AND l.enabled \
         AND p.taken_down_at IS NULL AND s.id = p.social_set_id AND s.deleted_at IS NULL"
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

/// Public: reports the link in bio page with `handle` to the operators ("Report this page" on
/// `/l/<handle>`). The report is stored and mailed to `CONTACT_TO`; an admin can then take the page
/// down (`PUT /admin/bio/{handle}/takedown`). `404` unless the page is live. `422 invalid_reason`,
/// `invalid_message`, `invalid_email`; `429` past 5 an hour for an address (the contact form's
/// limit). Past the daily caps (10 a day for an address, 20 for a page, 200 in all) the report is
/// still stored and shown to admins, only the mail is not sent. One reporter (their email) reports
/// one page once: a repeat is accepted and stored once.
#[utoipa::path(post, path = "/public/bio/{handle}/report", tag = "bio",
    params(("handle" = String, Path)), request_body = NewReport,
    responses((status = 202, body = serde_json::Value), (status = 400, body = Error),
        (status = 404, body = Error), (status = 413, body = Error), (status = 415, body = Error),
        (status = 422, body = Error), (status = 429, body = Error), (status = 500, body = Error),
        (status = 503, body = Error)))]
pub async fn report_bio(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(handle): Path<String>,
    request: axum::extract::Request,
) -> Response {
    use axum::extract::FromRequest;
    if !app.limiters.contact.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let body = match Json::<NewReport>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(r) => return crate::http::handlers::waitlist::rejected(&r).into_response(),
    };
    let (message, contact) = match checked_report(&body) {
        Ok(checked) => checked,
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    if let Err(r) = crate::services::turnstile::check(
        app.site.turnstile.as_ref(),
        body.turnstile_token.as_deref(),
        ip,
    )
    .await
    {
        return r.into_response();
    }
    let Some(handle) = handle_in(&handle) else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let stored = async {
        let q = "SELECT p.id, p.team_id, t.name FROM bio_pages p \
                 JOIN social_sets s ON s.id = p.social_set_id JOIN teams t ON t.id = p.team_id \
                 WHERE p.handle = $1 AND p.enabled AND p.taken_down_at IS NULL \
                 AND s.deleted_at IS NULL";
        let Some(row) = app
            .db
            .query_one_raw(sql(q, vec![handle.clone().into()]))
            .await?
        else {
            return Ok(None);
        };
        let id: Uuid = row.try_get("", "id")?;
        let team: Uuid = row.try_get("", "team_id")?;
        let name: String = row.try_get("", "name")?;
        let insert = sql(
            "INSERT INTO page_reports (id, kind, target, team_id, bio_id, reason, message, contact) \
             VALUES ($1, 'bio', $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
            vec![
                Uuid::now_v7().into(),
                handle.clone().into(),
                team.into(),
                id.into(),
                body.reason.clone().into(),
                message.clone().into(),
                contact.clone().into(),
            ],
        );
        let new = app.db.execute_raw(insert).await?.rows_affected() > 0;
        Ok::<_, DbErr>(Some((id, name, new)))
    };
    match stored.await {
        Ok(Some((id, name, true))) => {
            let told = Reported {
                kind: "bio",
                id,
                path: format!("/l/{handle}"),
                address: &handle,
                team: &name,
            };
            mail_report(&app, ip, told, &body.reason, &message, contact.as_deref()).await;
        }
        Ok(Some(_)) => {}
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "bio report"),
    }
    (StatusCode::ACCEPTED, Json(serde_json::json!({}))).into_response()
}
