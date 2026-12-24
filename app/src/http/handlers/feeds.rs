//! RSS and Atom feeds of a team (`/v1/feeds`): each posts its new items to the platforms of one
//! social set (`crate::services::feeds`). A feed posts on its own, so only owners, admins and full tokens
//! write them; every member and a read-only token read. A set token sees and writes its own
//! set's feeds only. Creates take a per-team advisory lock, so the cap holds.
use crate::database::DbErr;
use crate::http::extract::State;
use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use laravel::db;
use laravel::model::{create, update};
use serde_json::json;
use uuid::Uuid;

use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::{internal, Body};
use crate::http::handlers::idempotency::IDEMPOTENCY;
use crate::http::handlers::library::lock_team;
use crate::http::handlers::posts::accounts_in;
use crate::http::handlers::waitlist::error;
use crate::http::requests::feeds::FeedInput;
use crate::http::resources::feeds::Feed;
use crate::http::resources::waitlist::Error;
use crate::services::feeds::{self as reader, Item};
use crate::services::publish;
use crate::{
    models::{chrono_of, db_err, Feed as FeedRow},
    state::AppState,
};

/// Most feeds a team keeps.
pub const MAX_FEEDS: u64 = 20;
const MAX_URL: usize = 2048;
const MAX_TEMPLATE: usize = 2000;
const DEFAULT_TEMPLATE: &str = "{title}\n{link}";

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

/// `422 {"error": "invalid_feed", "field": field}`.
fn invalid(field: &str) -> Response {
    let body = json!({"error": "invalid_feed", "field": field});
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

fn unreadable(reason: &str) -> Response {
    let body = json!({"error": "feed_unreadable", "reason": reason});
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

fn feed_json(f: FeedRow) -> Feed {
    Feed {
        id: f.id,
        url: f.url,
        social_set_id: f.social_set_id,
        platforms: serde_json::from_value(f.platforms).unwrap_or_default(),
        template: f.template,
        mode: f.mode,
        active: f.active,
        last_checked_at: f.last_checked_at.map(chrono_of),
        last_error: f.last_error,
        items_posted: f.items_posted,
        created_at: chrono_of(f.created_at),
    }
}

/// The caller's feeds: the team's, a set token's own set's.
fn mine(a: &Actor) -> db::Builder<FeedRow> {
    let all = FeedRow::query().filter(FeedRow::team_id.eq(a.team.id));
    match a.set_id() {
        Some(set) => all.filter(FeedRow::social_set_id.eq(set)),
        None => all,
    }
}

async fn find(a: &Actor, id: Uuid) -> Result<Option<FeedRow>, DbErr> {
    mine(a)
        .filter(FeedRow::id.eq(id))
        .first()
        .await
        .map_err(db_err)
}

/// A request body that passed every check.
struct Valid {
    url: String,
    set: Uuid,
    platforms: Vec<String>,
    template: String,
    mode: String,
}

/// `old` is the feed an update replaces: switching it off, or keeping it off, on the same set and
/// platforms does not ask for their accounts, so a feed whose account is gone can be paused.
async fn checked(
    app: &AppState,
    a: &Actor,
    input: &FeedInput,
    old: Option<&FeedRow>,
) -> Result<Result<Valid, Response>, DbErr> {
    if input.url.len() > MAX_URL || !app.feeds.allows(&input.url) {
        return Ok(Err(invalid("url")));
    }
    let Some(set) = input.social_set_id.or(a.set_id()) else {
        return Ok(Err(invalid("social_set_id")));
    };
    let live = crate::models::SocialSet::live(a.team.id, set)
        .await
        .map_err(db_err)?;
    if live.is_none() || a.set_id().is_some_and(|own| own != set) {
        return Ok(Err(invalid("social_set_id")));
    }
    let mut platforms = input.platforms.clone();
    let mut seen = std::collections::HashSet::new();
    platforms.retain(|p| seen.insert(p.clone()));
    if let Some(p) = platforms
        .iter()
        .find(|p| matches!(p.as_str(), "tiktok" | "youtube" | "pinterest"))
    {
        let body = json!({"error": "platform_not_supported", "platform": p});
        return Ok(Err(
            (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
        ));
    }
    let accounts = accounts_in(a.team.id, set).await?;
    let connected = |p: &String| {
        publish::publisher(app, p).is_some() && accounts.iter().any(|(provider, _)| provider == p)
    };
    let paused = old.is_some_and(|o| {
        !input.active.unwrap_or(o.active)
            && o.social_set_id == set
            && o.platforms == json!(platforms)
    });
    if platforms.is_empty() || !(paused || platforms.iter().all(connected)) {
        return Ok(Err(invalid("platforms")));
    }
    let template = input
        .template
        .clone()
        .unwrap_or_else(|| DEFAULT_TEMPLATE.into());
    if template.trim().is_empty() || template.chars().count() > MAX_TEMPLATE {
        return Ok(Err(invalid("template")));
    }
    if !matches!(input.mode.as_str(), "draft" | "queue" | "now") {
        return Ok(Err(invalid("mode")));
    }
    Ok(Ok(Valid {
        url: input.url.clone(),
        set,
        platforms,
        template,
        mode: input.mode.clone(),
    }))
}

/// The team's feeds, oldest first.
#[utoipa::path(get, path = "/feeds", tag = "feeds",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = [Feed]), (status = 401, body = Error)))]
pub async fn index(a: Actor) -> Response {
    list_feeds(&a).await
}

/// The body of `GET /feeds`, shared with the MCP `list-feeds` tool.
pub async fn list_feeds(a: &Actor) -> Response {
    let rows = mine(a)
        .order_by(FeedRow::created_at.asc())
        .order_by(FeedRow::id.asc())
        .get()
        .await;
    match rows {
        Ok(rows) => Json(rows.into_iter().map(feed_json).collect::<Vec<_>>()).into_response(),
        Err(e) => internal(db_err(e), "feed list"),
    }
}

/// Adds a feed (owner, admin or a full token). The feed is read once: one that cannot be read or
/// parsed is `422 {"error":"feed_unreadable","reason"}`, and the items it holds now are marked
/// seen, so only later ones are posted. `422 {"error":"invalid_feed","field"}` names a bad
/// field, `422 {"error":"platform_not_supported","platform"}` TikTok, YouTube or Pinterest, and a 21st feed
/// is `422 too_many_feeds`.
#[utoipa::path(post, path = "/feeds", tag = "feeds",
    security(("session" = []), ("api_token" = [])), request_body = FeedInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Feed), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn create(
    State(app): State<AppState>,
    a: Actor,
    Body(input): Body<FeedInput>,
) -> Response {
    add_feed(&app, &a, input).await
}

async fn count(team: Uuid) -> laravel::Result<u64> {
    FeedRow::query()
        .filter(FeedRow::team_id.eq(team))
        .count()
        .await
}

fn too_many() -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, "too_many_feeds")
}

/// The body of `POST /feeds`, shared with the MCP `add-feed` tool.
pub async fn add_feed(app: &AppState, a: &Actor, input: FeedInput) -> Response {
    if !a.role.manages() {
        return forbidden();
    }
    let team = a.team.id;
    let done = async {
        let v = match checked(app, a, &input, None).await? {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        // Before the feed is asked for, so a full team calls nothing.
        if count(team).await.map_err(db_err)? >= MAX_FEEDS {
            return Ok(too_many());
        }
        let items: Vec<Item> = match app.feeds.items(&v.url).await {
            Ok(items) => items,
            Err(reason) => return Ok(unreadable(&reason)),
        };
        let id = Uuid::now_v7();
        let (set, url, platforms) = (v.set, v.url, json!(v.platforms));
        let (template, mode, by) = (v.template, v.mode, a.user_id);
        let made = db::transaction(async |_| {
            lock_team("feeds", team).await?;
            if count(team).await? >= MAX_FEEDS {
                return Ok(None);
            }
            create!(FeedRow {
                id,
                team_id: team,
                social_set_id: set,
                url,
                platforms,
                template,
                mode,
                last_checked_at: laravel::now(),
                created_by: by,
            })
            .await?;
            reader::seed(id, &items).await?;
            FeedRow::find(id).await
        })
        .await
        .map_err(db_err)?;
        Ok::<_, DbErr>(match made {
            Some(feed) => (StatusCode::CREATED, Json(feed_json(feed))).into_response(),
            None => too_many(),
        })
    };
    done.await.unwrap_or_else(|e| internal(e, "feed insert"))
}

/// One feed.
#[utoipa::path(get, path = "/feeds/{id}", tag = "feeds", params(("id" = Uuid, Path)),
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Feed), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show(a: Actor, Path(id): Path<Uuid>) -> Response {
    match find(&a, id).await {
        Ok(Some(f)) => Json(feed_json(f)).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "feed read"),
    }
}

/// Replaces a feed (owner, admin or a full token): the fields of `POST /feeds`, checked the same
/// way, and `active`. A new `url` is read once like a new feed's, and what it holds now is
/// never posted. Switching `active` back on starts the count of failed checks again; a feed can be
/// switched off while an account of its platforms is gone.
#[utoipa::path(put, path = "/feeds/{id}", tag = "feeds", params(("id" = Uuid, Path)),
    security(("session" = []), ("api_token" = [])), request_body = FeedInput,
    responses((status = 200, body = Feed), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn update(
    State(app): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Body(input): Body<FeedInput>,
) -> Response {
    if !a.role.manages() {
        return forbidden();
    }
    let done = async {
        let Some(old) = find(&a, id).await? else {
            return Ok(not_found());
        };
        let v = match checked(&app, &a, &input, Some(&old)).await? {
            Ok(v) => v,
            Err(res) => return Ok(res),
        };
        let active = input.active.unwrap_or(old.active);
        // Read before the transaction opens, so no connection waits on the feed.
        let moved = if v.url != old.url {
            match app.feeds.items(&v.url).await {
                Ok(items) => Some(items),
                Err(reason) => return Ok(unreadable(&reason)),
            }
        } else {
            None
        };
        let (set, platforms, template, mode) = (v.set, json!(v.platforms), v.template, v.mode);
        let url = v.url;
        let reactivated = active && !old.active;
        let saved = db::transaction(async |_| {
            update!(FeedRow::query().filter(FeedRow::id.eq(id)) {
                social_set_id: set,
                platforms,
                template,
                mode,
                active,
            })
            .await?;
            if reactivated {
                update!(FeedRow::query().filter(FeedRow::id.eq(id)) { failures: 0 }).await?;
            }
            if let Some(items) = moved {
                reader::seed(id, &items).await?;
                update!(FeedRow::query().filter(FeedRow::id.eq(id)) {
                    url,
                    etag: None::<String>,
                    last_modified: None::<String>,
                    last_error: None::<String>,
                    failures: 0,
                    last_checked_at: laravel::now(),
                })
                .await?;
            }
            FeedRow::find(id).await
        })
        .await
        .map_err(db_err)?;
        Ok::<_, DbErr>(match saved {
            Some(feed) => Json(feed_json(feed)).into_response(),
            None => not_found(),
        })
    };
    done.await.unwrap_or_else(|e| internal(e, "feed update"))
}

/// Removes a feed (owner, admin or a full token). The posts it made stay.
#[utoipa::path(delete, path = "/feeds/{id}", tag = "feeds", params(("id" = Uuid, Path)),
    security(("session" = []), ("api_token" = [])),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn destroy(a: Actor, Path(id): Path<Uuid>) -> Response {
    remove_feed(&a, id).await
}

/// The body of `DELETE /feeds/{id}`, shared with the MCP `remove-feed` tool.
pub async fn remove_feed(a: &Actor, id: Uuid) -> Response {
    if !a.role.manages() {
        return forbidden();
    }
    let done = async {
        let Some(feed) = find(a, id).await? else {
            return Ok(not_found());
        };
        FeedRow::query()
            .filter(FeedRow::id.eq(feed.id))
            .delete()
            .await
            .map_err(db_err)?;
        Ok::<_, DbErr>(StatusCode::NO_CONTENT.into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "feed delete"))
}

/// Checks a feed now (owner, admin or a full token), as the scheduler does every 15 minutes,
/// and answers the feed as the check left it. At most once a minute per feed, the scheduler's
/// checks and the one a create makes included: sooner is `429 checked_recently`.
#[utoipa::path(post, path = "/feeds/{id}/check", tag = "feeds", params(("id" = Uuid, Path)),
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Feed), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn check(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if !a.role.manages() {
        return forbidden();
    }
    let done = async {
        if find(&a, id).await?.is_none() {
            return Ok(not_found());
        }
        let Some(feed) = reader::claim(id, reader::CHECK_NOW_SECS, false).await? else {
            return Ok(reply(StatusCode::TOO_MANY_REQUESTS, "checked_recently"));
        };
        reader::check(&app, feed).await?;
        Ok::<_, DbErr>(match find(&a, id).await? {
            Some(f) => Json(feed_json(f)).into_response(),
            None => not_found(),
        })
    };
    done.await.unwrap_or_else(|e| internal(e, "feed check"))
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(index, create, show, update, destroy, check))]
pub struct Doc;
