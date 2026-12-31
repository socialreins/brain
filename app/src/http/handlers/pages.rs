//! Public pages of posts. A team switches them on (`teams.public_pages`, `PATCH /team`); then
//! `PUT /posts/{id}/page` gives a post a page: its text and media plus free `details`. The posts
//! of a group share one page (`post_pages.subject`). `GET /public/pages/{code}` serves it to
//! anyone once a post of it is `published`, and never shows ids, errors, first comments or
//! unpublished versions.
use crate::http::extract::State;
use std::collections::HashMap;

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use axum::{
    extract::Path,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use laravel::db;
use socialreins_core::team;
use uuid::Uuid;

use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::{internal, Body};
use crate::http::handlers::posts::{self as posts_api, PostId, ID_PARAM};
use crate::http::handlers::waitlist::error;
use crate::http::requests::pages::{NewReport, PageInput};
use crate::http::resources::pages::{Page, PageLink, PublicPage};
use crate::http::resources::waitlist::Error;
use crate::services::rate_limit::ClientIp;
use crate::{
    models::{chrono_of, db_err, Post, PostPage, PostTarget, Team as TeamRow},
    state::AppState,
};

const MAX_DETAILS: usize = 5000;
const CODE_CHARS: usize = 10;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

/// What a post's page hangs on: its group, else the post itself.
fn subject(p: &Post) -> Uuid {
    p.group_id.unwrap_or(p.id)
}

/// The published posts of `subject` in live sets, in the order of the posts list.
async fn published(team_id: Uuid, subject: Uuid) -> Result<Vec<Post>, DbErr> {
    Post::query()
        .filter(Post::team_id.eq(team_id))
        .filter(Post::status.eq("published"))
        .filter(Post::group_id.eq(subject) | Post::id.eq(subject))
        .filter(Post::in_live_set())
        .order_by(Post::scheduled_at.asc())
        .order_by(Post::created_at.asc())
        .order_by(Post::id.asc())
        .get()
        .await
        .map_err(db_err)
}

/// The page with `code`, its team and its published posts, when the public route serves it:
/// the page is enabled, the team has public pages on and a post of it is published.
pub(crate) async fn live(code: String) -> Result<Option<(PostPage, TeamRow, Vec<Post>)>, DbErr> {
    let page = PostPage::query()
        .filter(
            PostPage::code.eq(code)
                & PostPage::enabled.eq(true)
                & PostPage::taken_down_at.is_null(),
        )
        .first()
        .await
        .map_err(db_err)?;
    let Some(page) = page else { return Ok(None) };
    let team = TeamRow::query()
        .filter(TeamRow::id.eq(page.team_id) & TeamRow::public_pages.eq(true))
        .first()
        .await
        .map_err(db_err)?;
    let Some(team) = team else { return Ok(None) };
    let rows = published(team.id, page.subject).await?;
    Ok((!rows.is_empty()).then_some((page, team, rows)))
}

async fn page_json(team: &TeamRow, subject: Uuid, row: Option<PostPage>) -> Result<Page, DbErr> {
    let on = team.public_pages
        && row
            .as_ref()
            .is_some_and(|r| r.enabled && r.taken_down_at.is_none());
    let live = on && !published(team.id, subject).await?.is_empty();
    let (enabled, details, code) = match row {
        Some(r) => (r.enabled, r.details, Some(r.code)),
        None => (false, String::new(), None),
    };
    Ok(Page {
        enabled,
        details,
        code,
        live,
    })
}

/// The address of the public page of a post (`{web_url}/p/{code}`), when the public route
/// serves it now: the page is enabled, the team has public pages on and a post of it is
/// published in a live set.
pub async fn address(
    app: &AppState,
    team_id: Uuid,
    post_id: Uuid,
) -> Result<Option<String>, DbErr> {
    // Called from the scheduler and the automations, which are not a request.
    app.within(async {
        let post = Post::of_team(team_id, post_id).await.map_err(db_err)?;
        let Some(post) = post else { return Ok(None) };
        let subject = subject(&post);
        let page = PostPage::query()
            .filter(
                PostPage::subject.eq(subject)
                    & PostPage::enabled.eq(true)
                    & PostPage::taken_down_at.is_null(),
            )
            .first()
            .await
            .map_err(db_err)?;
        let Some(page) = page else { return Ok(None) };
        let on = TeamRow::query()
            .filter(TeamRow::id.eq(team_id) & TeamRow::public_pages.eq(true))
            .first()
            .await
            .map_err(db_err)?
            .is_some();
        if !on || published(team_id, subject).await?.is_empty() {
            return Ok(None);
        }
        let base = app.site.web_url.trim_end_matches('/');
        Ok(Some(format!("{base}/p/{}", page.code)))
    })
    .await
}

fn answer(found: Result<Option<Page>, DbErr>, what: &str) -> Response {
    match found {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, what),
    }
}

/// The public page of a post, or of its group: every post of a group answers the same. Before
/// the first save: `enabled` false, `details` empty and `code` null.
#[utoipa::path(get, path = "/posts/{id}/page", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Page), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    let found = async {
        let Some(post) = posts_api::find(&app.db, &a, id).await? else {
            return Ok(None);
        };
        let subject = subject(&post);
        let row = PostPage::query()
            .filter(PostPage::subject.eq(subject))
            .first()
            .await
            .map_err(db_err)?;
        page_json(&a.team, subject, row).await.map(Some)
    };
    answer(found.await, "post page read")
}

/// Saves the page of a post (of its group, when it has one), whatever the post's status. The
/// first save makes its `code`. `422 details_too_long` over 5000 characters; `422
/// public_pages_off` for `enabled: true` while the team has public pages off.
#[utoipa::path(put, path = "/posts/{id}/page", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PageInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Page), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 422, body = Error)))]
pub async fn save(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    Body(input): Body<PageInput>,
) -> Response {
    let post = match posts_api::find(&app.db, &a, id).await {
        Ok(Some(post)) => post,
        found => return answer(found.map(|_| None), "post page save"),
    };
    if input.details.chars().count() > MAX_DETAILS {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "details_too_long");
    }
    if input.enabled && !a.team.public_pages {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "public_pages_off");
    }
    let subject = subject(&post);
    // shortcut: a new code that is taken (one in 31^10 per page) fails the save with a 500 and
    // the next try draws another; loop like `teams::insert_team` if that ever shows up.
    let id = Uuid::now_v7();
    let team_id = a.team.id;
    let code = team::random_code(CODE_CHARS);
    let (details, enabled) = (input.details, input.enabled);
    let saved = async {
        db::query!(
            "INSERT INTO post_pages (id, team_id, subject, code, details, enabled) \
             VALUES ({id}, {team_id}, {subject}, {code}, {details}, {enabled}) \
             ON CONFLICT (subject) DO UPDATE \
             SET details = EXCLUDED.details, enabled = EXCLUDED.enabled, updated_at = now()"
        )
        .insert()
        .await
        .map_err(db_err)?;
        let row = PostPage::query()
            .filter(PostPage::subject.eq(subject))
            .first()
            .await
            .map_err(db_err)?;
        page_json(&a.team, subject, row).await.map(Some)
    };
    answer(saved.await, "post page save")
}

/// Public: the page with `code`, built from the first published post of it. `404` unless the
/// page is enabled, its team has public pages on and a post of it is published. Limited per IP.
#[utoipa::path(get, path = "/public/pages/{code}", tag = "posts",
    params(("code" = String, Path)),
    responses((status = 200, body = PublicPage,
            headers(("Cache-Control" = String, description = "`public, max-age=60`"))),
        (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn public(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(code): Path<String>,
) -> Response {
    if !app.limiters.page.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let found = async {
        let Some((page, team, mut rows)) = live(code).await? else {
            return Ok(None);
        };
        let targets = PostTarget::query()
            .filter(PostTarget::post_id.is_in(rows.iter().map(|p| p.id).collect::<Vec<_>>()))
            .filter(PostTarget::status.eq("published"))
            .order_by(PostTarget::created_at.asc())
            .order_by(PostTarget::id.asc())
            .get()
            .await
            .map_err(db_err)?;
        let platforms: HashMap<Uuid, &str> =
            rows.iter().map(|p| (p.id, p.platform.as_str())).collect();
        let links = targets
            .into_iter()
            .filter_map(|t| {
                Some(PageLink {
                    platform: (*platforms.get(&t.post_id)?).to_owned(),
                    url: t.remote_url?,
                })
            })
            .collect();
        let first = rows.swap_remove(0);
        Ok::<_, DbErr>(Some(PublicPage {
            team: team.name,
            body: socialreins_core::post::without_mentions(&first.body).into_owned(),
            media: serde_json::from_value(first.media).unwrap_or_default(),
            media_alt: first
                .media_alt
                .and_then(|alt| serde_json::from_value(alt).ok())
                .unwrap_or_default(),
            thread: serde_json::from_value(first.thread).unwrap_or_default(),
            details: page.details,
            newsletter: team.newsletter,
            published_at: chrono_of(first.published_at.unwrap_or(first.updated_at)),
            links,
        }))
    };
    match found.await {
        Ok(Some(p)) => ([(header::CACHE_CONTROL, "public, max-age=60")], Json(p)).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "public page read"),
    }
}

const REASONS: [&str; 4] = ["phishing", "spam", "illegal", "other"];
const MAX_REPORT_CHARS: usize = 1000;
/// Reports a day that are mailed, for each kind: from one IP address, about one target, and in all.
const REPORTS_PER_IP: i64 = 10;
const REPORTS_PER_TARGET: i64 = 20;
const REPORTS_PER_DAY: i64 = 200;

/// Checks a public report's reason, note and email, shared by the three kinds of report: the trimmed
/// note and the reporter's normalised address. The `Err` code is `invalid_reason`,
/// `invalid_message` or `invalid_email`.
pub(crate) fn checked_report(body: &NewReport) -> Result<(String, Option<String>), &'static str> {
    if !REASONS.contains(&body.reason.as_str()) {
        return Err("invalid_reason");
    }
    let message = body.message.as_deref().map(str::trim).unwrap_or_default();
    if message.chars().count() > MAX_REPORT_CHARS
        || message
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err("invalid_message");
    }
    let contact = match body
        .email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        Some(e) => match socialreins_core::email::normalize(e) {
            Some(e) => Some(e),
            None => return Err("invalid_email"),
        },
        None => None,
    };
    Ok((message.to_owned(), contact))
}

/// What a stored report is about: its `kind` as `page_reports` has it, its row's id and its public
/// address.
pub(crate) struct Reported<'a> {
    pub kind: &'static str,
    pub id: Uuid,
    pub path: String,
    pub address: &'a str,
    pub team: &'a str,
}

/// Mails a stored report to `CONTACT_TO`. The report is kept whatever happens here, so a flood
/// cannot silence real reports: the caps only decide whether it is also mailed, and the admin list
/// always has it.
pub(crate) async fn mail_report(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    told: Reported<'_>,
    reason: &str,
    message: &str,
    contact: Option<&str>,
) {
    let Reported {
        kind,
        id,
        path,
        address,
        team,
    } = told;
    let mut caps = vec![
        (format!("{kind}-report:{kind}:{id}"), REPORTS_PER_TARGET),
        (format!("{kind}-report:all"), REPORTS_PER_DAY),
    ];
    if let Some(ip) = ip {
        let key = format!(
            "{kind}-report:ip:{}",
            crate::services::rate_limit::bucket(ip)
        );
        caps.push((key, REPORTS_PER_IP));
    }
    let mailed = match crate::services::rate_limit::daily_reserve(&app.db, &caps).await {
        Ok(slot) => slot.is_some(),
        Err(e) => {
            tracing::error!(error = %e, kind, "report cap not read");
            false
        }
    };
    let (true, Some(to)) = (mailed, app.site.contact_to.clone()) else {
        return;
    };
    let name = match kind {
        "wall" => "Wall",
        "bio" => "Link in bio page",
        _ => "Page",
    };
    let web = &app.site.web_url;
    let text = format!(
        "{name}: {web}{path}\nTeam: {}\nReason: {reason}\nFrom: {}\n\n{message}\n\nTake it down in the admin console: {web}/admin/reports\n",
        team::inert(team),
        contact.unwrap_or("not given"),
    );
    let subject = format!("{name} report ({reason}): {address}");
    if let Err(e) = crate::mail::send_reply_to(&to, contact, &subject, text).await {
        // The report is stored, so the admin list has it.
        tracing::error!(error = %e, kind, "report mail not sent");
    }
}

/// Public: reports the page with `code` to the operators ("Report this page" on `/p/<code>`). The
/// report is stored and mailed to `CONTACT_TO`; an admin can then take the page down
/// (`PUT /admin/pages/{code}/takedown`). `404` unless the page is live. `422 invalid_reason`,
/// `invalid_message`, `invalid_email`; `429` past 5 an hour for an address (the contact form's
/// limit). Past the daily caps (10 a day for an address, 20 for a page, 200 in all) the report is
/// still stored and shown to admins, only the mail is not sent.
#[utoipa::path(post, path = "/public/pages/{code}/report", tag = "posts",
    params(("code" = String, Path)), request_body = NewReport,
    responses((status = 202, body = serde_json::Value), (status = 400, body = Error),
        (status = 404, body = Error), (status = 413, body = Error), (status = 415, body = Error),
        (status = 422, body = Error), (status = 429, body = Error), (status = 500, body = Error),
        (status = 503, body = Error)))]
pub async fn report(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(code): Path<String>,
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
    let (page, team) = match live(code.clone()).await {
        Ok(Some((page, team, _))) => (page, team),
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "report page read"),
    };
    let sql =
        "INSERT INTO page_reports (id, kind, target, team_id, page_id, reason, message, contact) \
               VALUES ($1, 'page', $2, $3, $4, $5, $6, $7)";
    let values = [
        Uuid::now_v7().into(),
        code.clone().into(),
        team.id.into(),
        page.id.into(),
        body.reason.clone().into(),
        message.clone().into(),
        contact.clone().into(),
    ];
    let stored = app
        .db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await;
    if let Err(e) = stored {
        return internal(e, "report insert");
    }
    let told = Reported {
        kind: "page",
        id: page.id,
        path: format!("/p/{code}"),
        address: &code,
        team: &team.name,
    };
    mail_report(&app, ip, told, &body.reason, &message, contact.as_deref()).await;
    (StatusCode::ACCEPTED, Json(serde_json::json!({}))).into_response()
}
