//! Post labels (decision 0030 in ArchBoss): a team's own list of names with a colour, put on
//! posts to find them again (the calendar, the post list and the analytics filter by one). They
//! belong to the team, never to a set, and never cross teams: a link is made only from a label
//! of the post's own team (`post_labels` points at `labels (id, team_id)`). Owners and admins,
//! and a whole-team token, make, change and delete labels; any member (and a set token, for its
//! set's posts) reads them and puts them on posts; a read-only token only reads, like
//! everywhere. Labels are a table of their own, so none of this writes to a post: a label made,
//! renamed, recoloured or deleted changes no post's text, time or status, and a label on a
//! post changes nothing about how it publishes.
use std::collections::HashMap;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use schemars::JsonSchema;
use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use serde_json::json;
use socialreins_core::team::name_up_to;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    api_tokens::{refuses_set_token, Actor},
    auth::{internal, Body},
    idempotency::IDEMPOTENCY,
    library::lock,
    posts::{find, one_json, PostId, ID_PARAM},
    waitlist::{error, Error},
};
use crate::state::AppState;

/// Most labels a team keeps.
const MAX_LABELS: i64 = 100;
/// Most labels one post carries.
pub const MAX_PER_POST: usize = 10;
const MAX_NAME: usize = 30;
/// The colours a label can have. Names, not values: the web app draws each in both themes.
const COLORS: [&str; 8] = [
    "gray", "red", "orange", "yellow", "green", "teal", "blue", "purple",
];

/// A label, as the team's list and every post carry it.
#[derive(Clone, Serialize, ToSchema)]
pub struct Label {
    pub id: Uuid,
    /// 1 to 30 characters, unique in the team ignoring case.
    pub name: String,
    /// `gray`, `red`, `orange`, `yellow`, `green`, `teal`, `blue` or `purple`.
    pub color: String,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct LabelInput {
    /// Required: trimmed, 1 to 30 characters, no control characters.
    #[serde(default)]
    pub name: String,
    /// One of `gray` (the default), `red`, `orange`, `yellow`, `green`, `teal`, `blue` or
    /// `purple`.
    pub color: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct PostLabels {
    /// Every label the post carries from now on: up to 10 labels of the team, each once. `[]`
    /// takes them all off.
    #[serde(default)]
    pub label_ids: Vec<Uuid>,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

/// `422 {"error": code, "field": field}`.
fn invalid(code: &str, field: &str) -> Response {
    let body = json!({"error": code, "field": field});
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn label_of(r: &QueryResult) -> Result<Label, DbErr> {
    Ok(Label {
        id: r.try_get("", "id")?,
        name: r.try_get("", "name")?,
        color: r.try_get("", "color")?,
    })
}

/// The labels each of `posts` carries, by name, for the `labels` of the Post JSON. One query.
pub(crate) async fn labels_of(
    db: &impl ConnectionTrait,
    posts: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Label>>, DbErr> {
    let mut map: HashMap<Uuid, Vec<Label>> = HashMap::new();
    if posts.is_empty() {
        return Ok(map);
    }
    let sql = "SELECT pl.post_id, l.id, l.name, l.color FROM post_labels pl \
        JOIN labels l ON l.id = pl.label_id AND l.team_id = pl.team_id \
        WHERE pl.post_id = ANY($1) ORDER BY lower(l.name), l.id";
    for r in db
        .query_all_raw(stmt(sql, vec![posts.to_vec().into()]))
        .await?
    {
        map.entry(r.try_get("", "post_id")?)
            .or_default()
            .push(label_of(&r)?);
    }
    Ok(map)
}

/// Makes `ids` the labels of `post` (every one now on it goes), all of the caller's team. `422
/// invalid_labels` with `field: label_ids` for more than 10, a repeated id, or one that is not
/// a label of the team (another team's counts as missing); run in the caller's transaction,
/// which the refusal leaves to roll back.
pub(crate) async fn attach(
    db: &impl ConnectionTrait,
    a: &Actor,
    post: Uuid,
    ids: &[Uuid],
) -> Result<Result<(), Response>, DbErr> {
    let refused = || Ok(Err(invalid("invalid_labels", "label_ids")));
    let mut once = ids.to_vec();
    once.sort();
    once.dedup();
    if once.len() != ids.len() || ids.len() > MAX_PER_POST {
        return refused();
    }
    // Two calls on one post take turns: neither deletes what the other is about to insert.
    lock(db, "post_labels", post).await?;
    db.execute_raw(stmt(
        "DELETE FROM post_labels WHERE post_id = $1",
        vec![post.into()],
    ))
    .await?;
    if ids.is_empty() {
        return Ok(Ok(()));
    }
    // `FOR KEY SHARE`: a label deleted at the same moment cannot slip out from under the link.
    let sql = "INSERT INTO post_labels (post_id, label_id, team_id) \
        SELECT $1, l.id, l.team_id FROM labels l WHERE l.team_id = $2 AND l.id = ANY($3) \
        FOR KEY SHARE OF l";
    let made = db
        .execute_raw(stmt(
            sql,
            vec![post.into(), a.team.id.into(), ids.to_vec().into()],
        ))
        .await?;
    if made.rows_affected() != ids.len() as u64 {
        return refused();
    }
    Ok(Ok(()))
}

/// Puts the labels of `from` on `to`, a copy the scheduler makes of a repeating post. A label
/// deleted at the same moment is left off the copy (the join waits for the deleter, then drops
/// it) instead of failing the copy and ending the series.
pub(crate) async fn copy(db: &impl ConnectionTrait, from: Uuid, to: Uuid) -> Result<(), DbErr> {
    let sql = "INSERT INTO post_labels (post_id, label_id, team_id) \
        SELECT $2, l.id, l.team_id FROM post_labels pl \
        JOIN labels l ON l.id = pl.label_id AND l.team_id = pl.team_id \
        WHERE pl.post_id = $1 FOR KEY SHARE OF l";
    db.execute_raw(stmt(sql, vec![from.into(), to.into()]))
        .await
        .map(|_| ())
}

/// The team's labels, by name ignoring case. Any member, any token, a set token included.
#[utoipa::path(get, path = "/labels", tag = "labels",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Vec<Label>), (status = 401, body = Error)))]
async fn index(State(app): State<AppState>, a: Actor) -> Response {
    list_labels(&app, &a).await
}

/// The body of `GET /labels`, shared with the MCP `list-labels` tool.
pub async fn list_labels(app: &AppState, a: &Actor) -> Response {
    let sql = "SELECT id, name, color FROM labels WHERE team_id = $1 ORDER BY lower(name), id";
    let rows = app
        .db
        .query_all_raw(stmt(sql, vec![a.team.id.into()]))
        .await;
    match rows.and_then(|rows| rows.iter().map(label_of).collect::<Result<Vec<_>, _>>()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "label list"),
    }
}

/// The name and the colour of an input (`None`: not sent), or the field that is wrong.
fn checked(input: LabelInput) -> Result<(String, Option<String>), &'static str> {
    let Some(name) = name_up_to(&input.name, MAX_NAME) else {
        return Err("name");
    };
    match input.color {
        Some(c) if !COLORS.contains(&c.as_str()) => Err("color"),
        c => Ok((name, c)),
    }
}

/// Owners and admins, and a whole-team token; anyone else is `403`.
fn refuses_member(a: &Actor) -> Option<Response> {
    if let Some(res) = refuses_set_token(a) {
        return Some(res);
    }
    (!a.role.manages()).then(|| reply(StatusCode::FORBIDDEN, "forbidden"))
}

/// Makes a label. Owners and admins. `422 invalid_label` names the bad `field`; a name the team
/// has already, ignoring case, is `409 label_name_taken`; over 100 labels is `422
/// too_many_labels`.
#[utoipa::path(post, path = "/labels", tag = "labels",
    security(("session" = []), ("api_token" = [])), request_body = LabelInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Label), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error)))]
async fn create(State(app): State<AppState>, a: Actor, Body(input): Body<LabelInput>) -> Response {
    if let Some(res) = refuses_member(&a) {
        return res;
    }
    let (name, color) = match checked(input) {
        Ok(v) => v,
        Err(field) => return invalid("invalid_label", field),
    };
    let team = a.team.id;
    let done = async {
        let txn = app.db.begin().await?;
        lock(&txn, "labels", team).await?;
        let count = txn
            .query_one_raw(stmt(
                "SELECT count(*) AS n FROM labels WHERE team_id = $1",
                vec![team.into()],
            ))
            .await?
            .map(|r| r.try_get::<i64>("", "n"))
            .transpose()?
            .unwrap_or(0);
        if count >= MAX_LABELS {
            return Ok(Err(reply(
                StatusCode::UNPROCESSABLE_ENTITY,
                "too_many_labels",
            )));
        }
        let sql = "INSERT INTO labels (id, team_id, name, color) VALUES ($1, $2, $3, $4) \
            ON CONFLICT DO NOTHING RETURNING id, name, color";
        let row = txn
            .query_one_raw(stmt(
                sql,
                vec![
                    Uuid::now_v7().into(),
                    team.into(),
                    name.into(),
                    color.unwrap_or_else(|| "gray".into()).into(),
                ],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(Err(reply(StatusCode::CONFLICT, "label_name_taken")));
        };
        let made = label_of(&row)?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(made))
    };
    match done.await {
        Ok(Ok(l)) => (StatusCode::CREATED, Json(l)).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "label insert"),
    }
}

/// Renames or recolours a label, checked as on create (a `color` left out keeps the label's); every post that carries it shows the
/// change and none is written to. Owners and admins.
#[utoipa::path(put, path = "/labels/{id}", tag = "labels",
    security(("session" = []), ("api_token" = [])), request_body = LabelInput,
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Label), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn update(
    State(app): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Body(input): Body<LabelInput>,
) -> Response {
    if let Some(res) = refuses_member(&a) {
        return res;
    }
    let (name, color) = match checked(input) {
        Ok(v) => v,
        Err(field) => return invalid("invalid_label", field),
    };
    let team = a.team.id;
    let done = async {
        let txn = app.db.begin().await?;
        lock(&txn, "labels", team).await?;
        let taken = txn
            .query_one_raw(stmt(
                "SELECT 1 AS n FROM labels WHERE team_id = $1 AND lower(name) = lower($2) \
                 AND id <> $3",
                vec![team.into(), name.clone().into(), id.into()],
            ))
            .await?;
        if taken.is_some() {
            return Ok(Err(reply(StatusCode::CONFLICT, "label_name_taken")));
        }
        let row = txn
            .query_one_raw(stmt(
                "UPDATE labels SET name = $3, color = COALESCE($4, color) \
                 WHERE id = $1 AND team_id = $2 RETURNING id, name, color",
                vec![id.into(), team.into(), name.into(), color.into()],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(Err(reply(StatusCode::NOT_FOUND, "not_found")));
        };
        let changed = label_of(&row)?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(changed))
    };
    match done.await {
        Ok(Ok(l)) => Json(l).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "label update"),
    }
}

/// Deletes a label and takes it off every post that carries it. The posts are not written to:
/// their text, time and status stay as they were. Owners and admins.
#[utoipa::path(delete, path = "/labels/{id}", tag = "labels",
    security(("session" = []), ("api_token" = [])),
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_member(&a) {
        return res;
    }
    let sql = "DELETE FROM labels WHERE id = $1 AND team_id = $2";
    match app
        .db
        .execute_raw(stmt(sql, vec![id.into(), a.team.id.into()]))
        .await
    {
        Ok(r) if r.rows_affected() > 0 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "label delete"),
    }
}

/// Sets the labels of a post, whatever its status but `deleted`. It is not an edit of the post:
/// nothing of the post is written (no new version, no approval asked again, no change to a
/// scheduled time), so a scheduled post publishes exactly as it would have. Any member, and a
/// set token for its set's posts. `422 invalid_labels` as on create.
#[utoipa::path(put, path = "/posts/{id}/labels", tag = "labels",
    security(("session" = []), ("api_token" = [])), request_body = PostLabels,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = super::posts::Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn put_post_labels(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    Body(input): Body<PostLabels>,
) -> Response {
    let done = async {
        let txn = app.db.begin().await?;
        let post = match find(&txn, &a, id).await? {
            Some(p) if p.status != "deleted" => p,
            _ => return Ok(Err(reply(StatusCode::NOT_FOUND, "not_found"))),
        };
        if let Err(res) = attach(&txn, &a, post.id, &input.label_ids).await? {
            return Ok(Err(res));
        }
        txn.commit().await?;
        one_json(&app.db, &a, post).await.map(Ok)
    };
    match done.await {
        Ok(Ok(p)) => Json(p).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "post labels"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(index, create))
        .routes(routes!(update, destroy))
        .routes(routes!(put_post_labels))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::get("/v1/labels", V1, index),
        Route::post("/v1/labels", V1, create),
        Route::put("/v1/labels/{id}", V1, update),
        Route::delete("/v1/labels/{id}", V1, destroy),
        Route::put("/v1/posts/{id}/labels", V1, put_post_labels),
    ]
}
