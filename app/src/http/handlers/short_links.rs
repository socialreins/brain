//! Short links (`crate::services::short_links`): where a code goes, for the web app's `/l/<code>`
//! redirect (no sign-in, and the one place a click is counted), and a post's own links with
//! their clicks. The admin switches for one link and for all of a team's
//! are in `admin.rs`.
use crate::database::FromQueryResult;
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use axum::{
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use socialreins_core::{bio, short};

use crate::http::extract::State;
use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::internal;
use crate::http::handlers::posts::{self, PostId, ID_PARAM};
use crate::http::handlers::waitlist::error;
use crate::http::resources::short_links::{Destination, ShortLink, ShortLinks};
use crate::http::resources::waitlist::Error;
use crate::services::rate_limit::ClientIp;
use crate::services::short_links::VISITOR_AGENT;
use crate::state::AppState;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn sql(text: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

/// The destination and, when `$2`, the day's count, in one statement: a link switched off a
/// moment ago is not counted, and what is counted is what is answered.
const RESOLVE: &str = "WITH l AS (SELECT s.id, s.url, \
        s.disabled_at IS NOT NULL OR t.short_links_off_at IS NOT NULL AS disabled \
      FROM short_links s JOIN teams t ON t.id = s.team_id WHERE s.code = $1), \
    hit AS (INSERT INTO short_link_clicks (link_id, day, clicks) \
      SELECT id, (now() AT TIME ZONE 'UTC')::date, 1 FROM l WHERE $2 AND NOT disabled \
      ON CONFLICT (link_id, day) DO UPDATE SET clicks = short_link_clicks.clicks + 1) \
    SELECT url, disabled FROM l";

/// Where the short link `code` goes, for the web app's `/l/<code>` redirect, and the click
/// counted in the same call. No sign-in. `200 {"url"}`: redirect the visitor there (`302`).
/// `404 not_found`: no such link, ever. `410 gone`: an admin switched the link or
/// all of its team's links off, or its post or team was deleted. A team without a live plan keeps its links working: they are already
/// out in the world.
///
/// A click is counted (one more for the link and the UTC day, nothing else) only when the
/// call carries the visitor's own `User-Agent` in `X-Visitor-User-Agent` and it is a
/// browser's: a missing or empty one, a crawler and a link-preview fetcher
/// (`socialreins_core::bio::is_visit`, the list link in bio uses) are answered without a count.
/// So the web app sends the header for a visitor's `GET` and leaves it out for anything it
/// does not want counted (a `HEAD`, a prefetch). The header is read and dropped: no address,
/// agent, cookie or visitor id is stored.
///
/// `429` past 120 a minute for an address; the web server's own calls (`X-Web-Key`) are not
/// limited. Never cached (`Cache-Control: no-store`).
#[utoipa::path(get, path = "/public/short-links/{code}", tag = "short links",
    params(("code" = String, Path, description = "The 7 characters after `/l/`."),
        ("X-Visitor-User-Agent" = Option<String>, Header,
            description = "The visitor's `User-Agent`, for the click count.")),
    responses((status = 200, body = Destination), (status = 404, body = Error),
        (status = 410, body = Error), (status = 429, body = Error)))]
pub async fn resolve(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    if !app.site.is_web_server(&headers) && !app.limiters.short_link.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let mut res = found(&app, &headers, &code).await;
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    res
}

async fn found(app: &AppState, headers: &HeaderMap, code: &str) -> Response {
    // Anything that is not shaped like a code is no link, without a lookup.
    if !short::is_code(code) {
        return reply(StatusCode::NOT_FOUND, "not_found");
    }
    let visitor = headers.get(VISITOR_AGENT).and_then(|v| v.to_str().ok());
    let counts = bio::is_visit(visitor);
    let row = app
        .db
        .query_one_raw(sql(RESOLVE, vec![code.into(), counts.into()]))
        .await;
    let row = match row {
        Ok(Some(r)) => r,
        Ok(None) => {
            let gone = "SELECT 1 FROM short_link_tombstones WHERE code = $1";
            return match app.db.query_one_raw(sql(gone, vec![code.into()])).await {
                Ok(Some(_)) => reply(StatusCode::GONE, "gone"),
                Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
                Err(e) => internal(e, "short link gone"),
            };
        }
        Err(e) => return internal(e, "short link"),
    };
    let read = (
        row.try_get::<String>("", "url"),
        row.try_get::<bool>("", "disabled"),
    );
    let (Ok(url), Ok(disabled)) = read else {
        return internal("unreadable link", "short link");
    };
    // Checked again on the way out: only an http or https address is ever a destination.
    if disabled || !(url.starts_with("https://") || url.starts_with("http://")) {
        return reply(StatusCode::GONE, "gone");
    }
    Json(Destination { url }).into_response()
}

/// A post's short links with their clicks. They are made when the post publishes, so a draft
/// or scheduled post has none yet. Any member of the team reads it (a token within its set, like
/// the post it names); another team's post is a `404`.
#[utoipa::path(get, path = "/posts/{id}/short-links", tag = "short links",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ShortLinks), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn of_post(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    let read = async {
        if posts::find(&app.db, &a, id).await?.is_none() {
            return Ok::<_, DbErr>(None);
        }
        let list = "SELECT l.code, $2 || '/l/' || l.code AS short_url, l.url, \
            COALESCE((SELECT sum(c.clicks) FROM short_link_clicks c WHERE c.link_id = l.id), 0)::bigint \
              AS clicks, \
            l.disabled_at IS NOT NULL OR t.short_links_off_at IS NOT NULL AS disabled, l.created_at \
            FROM short_links l JOIN teams t ON t.id = l.team_id WHERE l.post_id = $1 ORDER BY l.created_at, l.id";
        let stmt = sql(
            list,
            vec![id.into(), app.site.short_link_base.clone().into()],
        );
        Ok(Some(ShortLink::find_by_statement(stmt).all(&app.db).await?))
    };
    match read.await {
        Ok(Some(links)) => Json(ShortLinks { links }).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "short links of post"),
    }
}
