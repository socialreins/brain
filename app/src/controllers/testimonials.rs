//! Testimonials: a comment or mention a team keeps as a quote to reuse as content. The text and
//! the author are copied when it is made, so a purged inbox item (`INBOX_RETENTION_DAYS`) never
//! empties it, and `permission` records whether the person agreed to it being published again.
//! Any member adds one; only the person who did, or an owner or admin, changes or removes it.
use axum::{
    extract::{rejection::QueryRejection, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset};
use schemars::JsonSchema;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement, TransactionTrait, Value,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use socialreins_core::team::{self, Role};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    api_tokens::{refuses_set_token, Actor},
    auth::{internal, Body},
    idempotency::IDEMPOTENCY,
    waitlist::{error, Error},
};
use crate::{
    connectors::bluesky,
    models::{inbox_items, teams, testimonials},
    rate_limit::ClientIp,
    state::AppState,
};

/// Longest quote kept, in characters.
const MAX_TEXT: usize = 5000;
/// Longest note kept, in characters.
const MAX_NOTE: usize = 1000;
const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;
/// The one word each permission is kept as.
const PERMISSIONS: [&str; 3] = ["not_asked", "granted", "declined"];
/// The kinds a testimonial can come from: comments and mentions, never a DM or quiet activity.
const KINDS: [&str; 2] = ["comment", "mention"];

#[derive(Serialize, ToSchema)]
pub struct Testimonial {
    pub id: Uuid,
    /// The comment or mention it was copied from; `null` once that item is gone.
    pub inbox_item_id: Option<Uuid>,
    pub contact_id: Option<Uuid>,
    pub text: String,
    pub author_name: Option<String>,
    pub author_handle: Option<String>,
    pub platform: Option<String>,
    pub source_url: Option<String>,
    /// `not_asked`, `granted` or `declined`.
    pub permission: String,
    /// On the team's public wall (`/wall/<team>`). Only ever true while `permission` is
    /// `granted`.
    pub published: bool,
    /// When it went on the wall; `null` while it is off.
    pub published_at: Option<DateTime<FixedOffset>>,
    pub note: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct TestimonialPage {
    /// Newest first.
    pub items: Vec<Testimonial>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<Uuid>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct TestimonialQuery {
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct TestimonialInput {
    /// The comment or mention to keep. A DM or quiet activity is `422 not_a_comment`, and one
    /// already saved is `409 already_testimonial`.
    pub inbox_item_id: Uuid,
    /// The quote; absent or blank: the item's own text. Trimmed, 1 to 5000 characters.
    pub text: Option<String>,
    /// Trimmed, at most 1000 characters; blank is none.
    pub note: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestimonialChange {
    /// Trimmed, 1 to 5000 characters.
    pub text: Option<String>,
    /// Trimmed, at most 1000 characters; blank clears it.
    pub note: Option<String>,
    /// `not_asked`, `granted` or `declined`.
    pub permission: Option<String>,
    /// On the team's public wall. `true` needs `granted` (this request's permission or the one it
    /// already has), else `422 not_granted`. Moving the permission away from `granted` takes it
    /// off the wall.
    pub published: Option<bool>,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

/// `422 {"error": code, "field": field}`.
fn invalid(code: &str, field: &str) -> Response {
    let body = json!({"error": code, "field": field});
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

fn testimonial_json(t: testimonials::Model) -> Testimonial {
    Testimonial {
        id: t.id,
        inbox_item_id: t.inbox_item_id,
        contact_id: t.contact_id,
        text: t.text,
        author_name: t.author_name,
        author_handle: t.author_handle,
        platform: t.platform,
        source_url: t.source_url,
        permission: t.permission,
        published: t.published,
        published_at: t.published_at,
        note: t.note,
        created_by: t.created_by,
        created_at: t.created_at,
        updated_at: t.updated_at,
    }
}

/// A quote, trimmed, within the limit and not blank.
fn quote(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT {
        return None;
    }
    Some(text.to_owned())
}

/// A note, trimmed; blank is none.
fn note(raw: &str) -> Option<String> {
    let note = raw.trim();
    (!note.is_empty() && note.chars().count() <= MAX_NOTE).then(|| note.to_owned())
}

/// Whether `a` may change or remove `t`: the member who added it, an owner, an admin, or a token.
fn may_change(a: &Actor, t: &testimonials::Model) -> bool {
    a.token.is_some() || a.role != Role::Member || t.created_by == a.user_id
}

/// The team's testimonials, newest first, a page at a time.
#[utoipa::path(get, path = "/testimonials", tag = "testimonials",
    security(("session" = []), ("api_token" = [])), params(TestimonialQuery),
    responses((status = 200, body = TestimonialPage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
async fn index(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<TestimonialQuery>, QueryRejection>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let mut values: Vec<Value> = vec![a.team.id.into()];
    let mut sql = String::from("SELECT t.* FROM testimonials t WHERE t.team_id = $1");
    if let Some(c) = q.cursor {
        values.push(c.into());
        let p = values.len();
        sql += &format!(
            " AND (t.created_at, t.id) < \
             (SELECT c.created_at, c.id FROM testimonials c WHERE c.id = ${p} AND c.team_id = $1)"
        );
    }
    values.push(((limit + 1) as i64).into());
    sql += &format!(
        " ORDER BY t.created_at DESC, t.id DESC LIMIT ${}",
        values.len()
    );
    let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    match testimonials::Entity::find()
        .from_raw_sql(stmt)
        .all(&app.db)
        .await
    {
        Ok(mut rows) => {
            let more = rows.len() as u64 > limit;
            rows.truncate(limit as usize);
            let next_cursor = more.then(|| rows.last().map(|r| r.id)).flatten();
            let items = rows.into_iter().map(testimonial_json).collect();
            Json(TestimonialPage { items, next_cursor }).into_response()
        }
        Err(e) => internal(e, "testimonial list"),
    }
}

/// Keeps a comment or mention as a testimonial, copying its text and author.
#[utoipa::path(post, path = "/testimonials", tag = "testimonials",
    security(("session" = []), ("api_token" = [])), request_body = TestimonialInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Testimonial), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Error)))]
async fn create(
    State(app): State<AppState>,
    a: Actor,
    Body(input): Body<TestimonialInput>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    if input.text.as_deref().is_some_and(|t| quote(t).is_none()) {
        return invalid("invalid_testimonial", "text");
    }
    if input.note.as_deref().is_some_and(|n| note(n).is_none()) {
        return invalid("invalid_testimonial", "note");
    }
    let item = match inbox_items::Entity::find_by_id(input.inbox_item_id)
        .filter(inbox_items::Column::TeamId.eq(a.team.id))
        .one(&app.db)
        .await
    {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "testimonial item"),
    };
    if !KINDS.contains(&item.kind.as_str()) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_a_comment");
    }
    let text = match input.text.as_deref() {
        Some(raw) => quote(raw),
        None => quote(&item.text),
    };
    let Some(text) = text else {
        return invalid("invalid_testimonial", "text");
    };
    let saved = testimonials::Entity::find()
        .filter(testimonials::Column::TeamId.eq(a.team.id))
        .filter(testimonials::Column::InboxItemId.eq(item.id))
        .one(&app.db)
        .await;
    match saved {
        Ok(Some(_)) => return reply(StatusCode::CONFLICT, "already_testimonial"),
        Ok(None) => {}
        Err(e) => return internal(e, "testimonial lookup"),
    }
    let row = testimonials::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(a.team.id),
        inbox_item_id: Set(Some(item.id)),
        contact_id: Set(item.contact_id),
        text: Set(text),
        author_name: Set(item.author_name),
        author_handle: Set(item.author_handle),
        platform: Set(Some(item.platform)),
        source_url: Set(item
            .permalink
            .or_else(|| bluesky::post_url(&item.remote_id))),
        permission: Set("not_asked".into()),
        note: Set(input.note.as_deref().and_then(note)),
        created_by: Set(a.user_id),
        ..Default::default()
    };
    match testimonials::Entity::insert(row)
        .exec_with_returning(&app.db)
        .await
    {
        // Two saves of one item at once: the second loses on the index.
        Err(DbErr::Query(e)) if e.to_string().contains("testimonials_one_per_item") => {
            reply(StatusCode::CONFLICT, "already_testimonial")
        }
        Err(e) => internal(e, "testimonial insert"),
        Ok(t) => (StatusCode::CREATED, Json(testimonial_json(t))).into_response(),
    }
}

/// Trims the quote or note, records the person's permission, and puts the testimonial on the
/// team's public wall or takes it off. `422 not_granted` for `published: true` while its
/// permission is not `granted`.
#[utoipa::path(patch, path = "/testimonials/{id}", tag = "testimonials",
    security(("session" = []), ("api_token" = [])), request_body = TestimonialChange,
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Testimonial), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn update(
    State(app): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Body(input): Body<TestimonialChange>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = match testimonials::Entity::find_by_id(id)
        .filter(testimonials::Column::TeamId.eq(a.team.id))
        .one(&app.db)
        .await
    {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "testimonial read"),
    };
    if !may_change(&a, &found) {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let now = chrono::Utc::now().fixed_offset();
    let mut row = testimonials::ActiveModel {
        id: Set(found.id),
        updated_at: Set(now),
        ..Default::default()
    };
    if let Some(text) = input.text.as_deref() {
        let Some(text) = quote(text) else {
            return invalid("invalid_testimonial", "text");
        };
        row.text = Set(text);
    }
    if let Some(raw) = input.note.as_deref() {
        match note(raw) {
            Some(n) => row.note = Set(Some(n)),
            None if raw.trim().is_empty() => row.note = Set(None),
            None => return invalid("invalid_testimonial", "note"),
        }
    }
    if let Some(permission) = input.permission.as_deref() {
        if !PERMISSIONS.contains(&permission) {
            return invalid("invalid_testimonial", "permission");
        }
        row.permission = Set(permission.to_owned());
    }
    // Nothing goes on the wall without the person's yes: one that may not be reused cannot be
    // published, and moving the permission away from `granted` takes it off the wall.
    let permission = input
        .permission
        .as_deref()
        .unwrap_or(found.permission.as_str());
    let published = input
        .published
        .unwrap_or(found.published && permission == "granted");
    if published && permission != "granted" {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_granted");
    }
    if published != found.published {
        row.published = Set(published);
        row.published_at = Set(published.then_some(now));
    }
    match testimonials::Entity::update(row).exec(&app.db).await {
        Ok(t) => Json(testimonial_json(t)).into_response(),
        Err(e) => internal(e, "testimonial update"),
    }
}

/// Removes a testimonial; the words are gone with it, and so is its place on the wall.
#[utoipa::path(delete, path = "/testimonials/{id}", tag = "testimonials",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = match testimonials::Entity::find_by_id(id)
        .filter(testimonials::Column::TeamId.eq(a.team.id))
        .one(&app.db)
        .await
    {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "testimonial read"),
    };
    if !may_change(&a, &found) {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    // Off the wall first, so a page being read as it is deleted never shows words that are gone.
    let deleted = async {
        let txn = app.db.begin().await?;
        if found.published {
            let sql = "UPDATE testimonials SET published = false, published_at = NULL \
                       WHERE id = $1";
            let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, [id.into()]);
            txn.execute_raw(stmt).await?;
        }
        testimonials::Entity::delete_by_id(found.id)
            .exec(&txn)
            .await?;
        txn.commit().await
    };
    match deleted.await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e, "testimonial delete"),
    }
}

/// One quote as the wall shows it: the words, who said them, the network and when it went on.
/// Never the source link, the note, the contact or any of our ids.
#[derive(Serialize, ToSchema)]
pub struct WallQuote {
    pub text: String,
    pub author_name: Option<String>,
    pub author_handle: Option<String>,
    pub platform: Option<String>,
    pub published_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct Wall {
    /// The team's name.
    pub team: String,
    /// Newest first.
    pub items: Vec<WallQuote>,
}

/// The most quotes one wall answers, newest first.
const WALL_MAX: u64 = 200;

/// Public: the wall of a team, named by its address (slug, else code): the testimonials it chose
/// to put on it, newest first, for `/wall/<team>` in the web app. `404` for an address that is no
/// team's; a team with nothing on its wall answers an empty list. Limited per IP.
#[utoipa::path(get, path = "/public/testimonials/{team}", tag = "testimonials",
    params(("team" = String, Path)),
    responses((status = 200, body = Wall,
            headers(("Cache-Control" = String, description = "`public, max-age=300`"))),
        (status = 404, body = Error), (status = 429, body = Error)))]
async fn wall(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(team): Path<String>,
) -> Response {
    if !app.wall_limiter.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let named = team.trim().to_ascii_lowercase();
    if team::parse_code(&named).is_none() && team::slug(&named).is_err() {
        return not_found();
    }
    let found = async {
        // A slug never equals a code (`insert_team`), and the code wins if one ever did.
        let sql = "SELECT * FROM teams WHERE code = $1 OR lower(slug) = $1 \
                   ORDER BY (code = $1) DESC LIMIT 1";
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, [named.into()]);
        let Some(row) = teams::Entity::find()
            .from_raw_sql(stmt)
            .one(&app.db)
            .await?
        else {
            return Ok(None);
        };
        let rows = testimonials::Entity::find()
            .filter(testimonials::Column::TeamId.eq(row.id))
            .filter(testimonials::Column::Published.eq(true))
            .filter(testimonials::Column::Permission.eq("granted"))
            .filter(testimonials::Column::PublishedAt.is_not_null())
            .order_by_desc(testimonials::Column::PublishedAt)
            .order_by_desc(testimonials::Column::Id)
            .limit(WALL_MAX)
            .all(&app.db)
            .await?;
        let items = rows
            .into_iter()
            .filter_map(|t| {
                Some(WallQuote {
                    text: t.text,
                    author_name: t.author_name,
                    author_handle: t.author_handle,
                    platform: t.platform,
                    published_at: t.published_at?,
                })
            })
            .collect();
        Ok::<_, DbErr>(Some(Wall {
            team: row.name,
            items,
        }))
    };
    match found.await {
        Ok(Some(w)) => ([(header::CACHE_CONTROL, "public, max-age=300")], Json(w)).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "public testimonials read"),
    }
}

/// `/testimonials` routes; a set-scoped token is `403 team_token_required` on each.
pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(index, create))
        .routes(routes!(update, destroy))
        .routes(routes!(wall))
}
