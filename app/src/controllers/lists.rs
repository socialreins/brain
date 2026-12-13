//! Post lists: ordered groups of posts, such as a series of short videos. A post's 1-based
//! position in a list is its "Part N"; nothing is added to captions. A list is team-wide
//! (`social_set_id` null) or tied to one set, whose posts alone it then holds; a post can be in
//! several lists. A set token sees team-wide lists and its set's, and inside them only its set's
//! posts; positions are numbered over the posts the caller sees, so a deleted post (or one out
//! of reach) never leaves a gap. Item writes lock the list row and rewrite every position in one
//! transaction. Every route takes an API token too (`Actor`), and token writes take an optional
//! `Idempotency-Key` header (see `idempotency`). On a network with playlists a list is also a
//! playlist of each account its posts publish on (`crate::playlists`): `playlists` of a list and
//! of each `lists` entry of a post say how that stands.
use std::collections::HashMap;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset, Utc};
use schemars::JsonSchema;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use socialreins_core::team;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::numbered::{AccountParam, ListId, PostParam, ID_PARAM};
use super::{
    api_tokens::Actor,
    auth::{internal, Body},
    connections::live_sets,
    idempotency::IDEMPOTENCY,
    posts::{self, Post},
    waitlist::{error, Error},
};
use crate::{
    models::{post_lists, posts as post_rows, social_sets},
    playlists::{self, InPlaylist, Playlist},
    state::AppState,
};

#[derive(Serialize, ToSchema)]
pub struct PostList {
    pub id: Uuid,
    /// The list's number, unique over every team: the address web pages use. Every `{id}` of a
    /// list route takes it as well as `id`.
    pub number: i64,
    /// `null` for a team-wide list.
    pub social_set_id: Option<Uuid>,
    pub name: String,
    /// The description of the list's playlists; may be empty.
    pub description: String,
    /// `public` (the default), `unlisted` or `private`: the privacy of the list's playlists.
    pub privacy: String,
    /// Unused, always `{}`: see `playlists` of the list.
    #[schema(value_type = Object)]
    pub remote_ids: serde_json::Value,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

/// A list with its posts in order.
#[derive(Serialize, ToSchema)]
pub struct ListDetail {
    #[serde(flatten)]
    pub list: PostList,
    pub items: Vec<Item>,
    /// The list's playlist on each account of its set (a team-wide list: of the team), made by
    /// itself as soon as a post of the list is scheduled there.
    pub playlists: Vec<Playlist>,
}

#[derive(Serialize, ToSchema)]
pub struct Item {
    pub post_id: Uuid,
    /// 1-based: the post is the Nth post of the list.
    pub position: i64,
    /// 1-based: "Part N" of the list. A list of posts for several networks holds one post per
    /// network and part, so this counts the post among those of its own network.
    pub part: i64,
    pub post: Post,
}

/// A list a post is in, as every post carries it.
#[derive(Serialize, ToSchema)]
pub struct ListRef {
    pub id: Uuid,
    /// The list's `number`.
    pub number: i64,
    pub name: String,
    pub position: i64,
    /// "Part N": the post's place among the list's posts of its own network, from 1.
    pub part: i64,
    /// Where the post stands in the list's playlists: one entry per account it is published on
    /// whose network has playlists.
    pub playlists: Vec<InPlaylist>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct ListInput {
    /// 1 to 60 characters.
    pub name: String,
    /// A live set of the team; absent for a team-wide list, or a set token's own set.
    pub social_set_id: Option<Uuid>,
    /// The description of the list's playlists, at most 1000 characters; absent is none.
    pub description: Option<String>,
    /// `public` (the default), `unlisted` or `private`.
    pub privacy: Option<String>,
}

/// Any of the three; an absent one keeps its value. Playlists that exist are updated to match.
#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct ListEdit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub privacy: Option<String>,
}

/// A playlist description: trimmed, at most `MAX_DESCRIPTION_CHARS`, no `<` or `>` (YouTube
/// refuses them) and no control character but a line break.
fn description(raw: &str) -> Option<String> {
    let d = raw.trim();
    let ok = d.chars().count() <= playlists::MAX_DESCRIPTION_CHARS
        && !d
            .chars()
            .any(|c| "<>".contains(c) || (c.is_control() && c != '\n'));
    ok.then(|| d.to_owned())
}

/// A list name the networks take as a playlist title too.
fn list_name(raw: &str) -> Option<String> {
    team::name(raw).filter(|n| !n.contains(['<', '>']))
}

fn privacy(raw: &str) -> Option<String> {
    playlists::PRIVACIES.contains(&raw).then(|| raw.to_owned())
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct AddPost {
    pub post_id: Uuid,
    /// 1-based; absent or past the end appends. A post already in the list moves.
    pub position: Option<i32>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct Order {
    /// Every post of the list the caller sees, each once, in the new order.
    pub post_ids: Vec<Uuid>,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn invalid(code: &str) -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, code)
}

fn list_json(l: post_lists::Model) -> PostList {
    PostList {
        id: l.id,
        number: l.number,
        social_set_id: l.social_set_id,
        name: l.name,
        description: l.description,
        privacy: l.privacy,
        remote_ids: l.remote_ids,
        created_at: l.created_at,
        updated_at: l.updated_at,
    }
}

/// Lists the caller sees: live, of a live set (or team-wide), and for a set token team-wide or
/// its set's.
fn visible(a: &Actor) -> Condition {
    let team_wide = post_lists::Column::SocialSetId.is_null();
    let mut c = Condition::all()
        .add(post_lists::Column::TeamId.eq(a.team.id))
        .add(post_lists::Column::DeletedAt.is_null())
        .add(
            Condition::any()
                .add(team_wide.clone())
                .add(post_lists::Column::SocialSetId.in_subquery(live_sets())),
        );
    if let Some(set) = a.set_id() {
        c = c.add(
            Condition::any()
                .add(team_wide)
                .add(post_lists::Column::SocialSetId.eq(set)),
        );
    }
    c
}

async fn find(
    db: &impl ConnectionTrait,
    a: &Actor,
    id: Uuid,
    lock: bool,
) -> Result<Option<post_lists::Model>, DbErr> {
    let sel = post_lists::Entity::find_by_id(id).filter(visible(a));
    if lock {
        sel.lock_exclusive().one(db).await
    } else {
        sel.one(db).await
    }
}

/// Whether an item's post is seen: its set is live, it is not `deleted`, it matches a set-tied
/// list, and it is in a set token's set (`$2`). Needs `p`, `s` and `l` joined.
const SEEN: &str = "s.deleted_at IS NULL AND p.status <> 'deleted' \
    AND (l.social_set_id IS NULL OR l.social_set_id = p.social_set_id) \
    AND ($2::uuid IS NULL OR p.social_set_id = $2)";

const JOINS: &str = "FROM post_list_items i JOIN post_lists l ON l.id = i.list_id \
    JOIN posts p ON p.id = i.post_id JOIN social_sets s ON s.id = p.social_set_id";

struct Placed {
    list_id: Uuid,
    number: i64,
    name: String,
    post_id: Uuid,
    position: i64,
    part: i64,
}

/// The seen items of list `list`, or of every live list holding one of `posts`, numbered from 1
/// over the seen items of each list. Ordered by list, then position.
async fn placed(
    db: &impl ConnectionTrait,
    a: &Actor,
    list: Option<Uuid>,
    posts: Option<&[Uuid]>,
) -> Result<Vec<Placed>, DbErr> {
    let sql = format!(
        "SELECT list_id, number, name, post_id, position, part FROM ( \
           SELECT i.list_id, l.number, l.name, l.created_at, i.post_id, \
             row_number() OVER (PARTITION BY i.list_id ORDER BY i.position) AS position, \
             row_number() OVER (PARTITION BY i.list_id, p.platform ORDER BY i.position) AS part \
           {JOINS} \
           WHERE l.team_id = $1 AND l.deleted_at IS NULL AND {SEEN} \
             AND ($3::uuid IS NULL OR i.list_id = $3) \
             AND ($4::jsonb IS NULL OR i.list_id IN (SELECT list_id FROM post_list_items \
               WHERE post_id IN (SELECT jsonb_array_elements_text($4)::uuid)))) x \
         WHERE $4::jsonb IS NULL OR post_id IN (SELECT jsonb_array_elements_text($4)::uuid) \
         ORDER BY created_at, list_id, position"
    );
    let posts = posts.map(|p| serde_json::json!(p));
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            a.team.id.into(),
            a.set_id().into(),
            list.into(),
            posts.into(),
        ],
    );
    db.query_all_raw(stmt)
        .await?
        .iter()
        .map(|r| {
            Ok(Placed {
                list_id: r.try_get("", "list_id")?,
                number: r.try_get("", "number")?,
                name: r.try_get("", "name")?,
                post_id: r.try_get("", "post_id")?,
                position: r.try_get("", "position")?,
                part: r.try_get("", "part")?,
            })
        })
        .collect()
}

/// The lists each of `posts` is in, for the `lists` of the Post JSON. One query.
pub(crate) async fn lists_of(
    db: &impl ConnectionTrait,
    a: &Actor,
    posts: &[Uuid],
) -> Result<HashMap<Uuid, Vec<ListRef>>, DbErr> {
    let mut map: HashMap<Uuid, Vec<ListRef>> = HashMap::new();
    if posts.is_empty() {
        return Ok(map);
    }
    let placed = placed(db, a, None, Some(posts)).await?;
    // Only posts in a list are asked about.
    let mut held: HashMap<(Uuid, Uuid), Vec<InPlaylist>> = HashMap::new();
    if !placed.is_empty() {
        let ids: Vec<Uuid> = placed.iter().map(|p| p.post_id).collect();
        for (key, p) in playlists::of_posts(db, &ids).await? {
            held.entry(key).or_default().push(p);
        }
    }
    for p in placed {
        map.entry(p.post_id).or_default().push(ListRef {
            id: p.list_id,
            number: p.number,
            name: p.name,
            position: p.position,
            part: p.part,
            playlists: held.remove(&(p.list_id, p.post_id)).unwrap_or_default(),
        });
    }
    Ok(map)
}

/// Every item of a list in stored order, with whether the caller sees it.
async fn order_of(
    db: &impl ConnectionTrait,
    a: &Actor,
    list: Uuid,
) -> Result<Vec<(Uuid, bool)>, DbErr> {
    let sql = format!(
        "SELECT i.post_id, ({SEEN}) AS seen {JOINS} WHERE i.list_id = $1 ORDER BY i.position"
    );
    let stmt =
        Statement::from_sql_and_values(DbBackend::Postgres, sql, [list.into(), a.set_id().into()]);
    db.query_all_raw(stmt)
        .await?
        .iter()
        .map(|r| Ok((r.try_get("", "post_id")?, r.try_get("", "seen")?)))
        .collect()
}

/// Replaces a list's items with `ids`, numbered from 1. Run under the list row lock.
async fn rewrite(db: &impl ConnectionTrait, list: Uuid, ids: &[Uuid]) -> Result<(), DbErr> {
    let pg = |sql: &str, v: Vec<sea_orm::Value>| {
        Statement::from_sql_and_values(DbBackend::Postgres, sql, v)
    };
    db.execute_raw(pg(
        "DELETE FROM post_list_items WHERE list_id = $1",
        vec![list.into()],
    ))
    .await?;
    db.execute_raw(pg(
        "INSERT INTO post_list_items (list_id, post_id, position) \
         SELECT $1, e.v::uuid, e.n::int FROM jsonb_array_elements_text($2) WITH ORDINALITY e(v, n)",
        vec![list.into(), serde_json::json!(ids).into()],
    ))
    .await?;
    db.execute_raw(pg(
        "UPDATE post_lists SET updated_at = now() WHERE id = $1",
        vec![list.into()],
    ))
    .await
    .map(|_| ())
}

/// Puts `post` at `position` (1-based over the items the caller sees; absent or past the end
/// appends) of list `list_id`, moving it when it is already there. Locks the list row, so run it
/// in a transaction. `404` for a list the caller does not see; `422 invalid_post` for a deleted
/// post; `422 invalid_set` when a set-tied list is of another set than the post.
pub(crate) async fn place(
    db: &impl ConnectionTrait,
    a: &Actor,
    list_id: Uuid,
    post: &post_rows::Model,
    position: Option<i32>,
) -> Result<Result<(), Response>, DbErr> {
    if position.is_some_and(|p| p < 1) {
        return Ok(Err(invalid("invalid_position")));
    }
    let Some(list) = find(db, a, list_id, true).await? else {
        return Ok(Err(not_found()));
    };
    if post.status == "deleted" {
        return Ok(Err(invalid("invalid_post")));
    }
    if list.social_set_id.is_some_and(|s| s != post.social_set_id) {
        return Ok(Err(invalid("invalid_set")));
    }
    let mut order = order_of(db, a, list.id).await?;
    order.retain(|(id, _)| *id != post.id);
    // The stored index of the item now seen at `position`, which the post goes before.
    let at = position.and_then(|p| {
        order
            .iter()
            .enumerate()
            .filter(|(_, (_, seen))| *seen)
            .nth(p as usize - 1)
            .map(|(i, _)| i)
    });
    let at = at.unwrap_or(order.len());
    order.insert(at, (post.id, true));
    let ids: Vec<Uuid> = order.into_iter().map(|(id, _)| id).collect();
    rewrite(db, list.id, &ids).await?;
    Ok(Ok(()))
}

/// The list with its seen posts in order.
async fn detail(
    db: &impl ConnectionTrait,
    a: &Actor,
    list: post_lists::Model,
) -> Result<ListDetail, DbErr> {
    let placed = placed(db, a, Some(list.id), None).await?;
    let ids: Vec<Uuid> = placed.iter().map(|p| p.post_id).collect();
    let rows = post_rows::Entity::find()
        .filter(post_rows::Column::Id.is_in(ids))
        .all(db)
        .await?;
    let mut by_id: HashMap<Uuid, Post> = posts::posts_json(db, a, rows)
        .await?
        .into_iter()
        .map(|p| (p.id, p))
        .collect();
    let items = placed
        .into_iter()
        .filter_map(|p| {
            by_id.remove(&p.post_id).map(|post| Item {
                post_id: p.post_id,
                position: p.position,
                part: p.part,
                post,
            })
        })
        .collect();
    let set = list.social_set_id.or(a.set_id());
    let playlists = playlists::of_list(db, a.team.id, list.id, set).await?;
    Ok(ListDetail {
        list: list_json(list),
        items,
        playlists,
    })
}

/// `200` with the list's detail, read after a write.
async fn detail_reply(app: &AppState, a: &Actor, id: Uuid, what: &str) -> Response {
    let found = async {
        match find(&app.db, a, id, false).await? {
            Some(l) => detail(&app.db, a, l).await.map(Some),
            None => Ok(None),
        }
    };
    match found.await {
        Ok(Some(d)) => Json(d).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, what),
    }
}

/// The lists the caller sees, oldest first, without their posts.
#[utoipa::path(get, path = "/lists", tag = "lists",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = [PostList]), (status = 401, body = Error)))]
async fn list(State(app): State<AppState>, a: Actor) -> Response {
    list_lists(&app, &a).await
}

/// The body of `GET /lists`, shared with the MCP `list-lists` tool.
pub async fn list_lists(app: &AppState, a: &Actor) -> Response {
    let found = post_lists::Entity::find()
        .filter(visible(a))
        .order_by_asc(post_lists::Column::CreatedAt)
        .order_by_asc(post_lists::Column::Id)
        .all(&app.db)
        .await;
    match found {
        Ok(rows) => Json(rows.into_iter().map(list_json).collect::<Vec<_>>()).into_response(),
        Err(e) => internal(e, "list list"),
    }
}

/// Creates a list, team-wide or tied to one set. A set token's list defaults to its own set; another
/// set is `422 invalid_set`.
#[utoipa::path(post, path = "/lists", tag = "lists",
    security(("session" = []), ("api_token" = [])), request_body = ListInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = ListDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
async fn create(State(app): State<AppState>, a: Actor, Body(input): Body<ListInput>) -> Response {
    create_list(&app, &a, input).await
}

/// The body of `POST /lists`, shared with the MCP `create-list` tool.
pub async fn create_list(app: &AppState, a: &Actor, input: ListInput) -> Response {
    let Some(name) = list_name(&input.name) else {
        return invalid("invalid_name");
    };
    let Some(about) = description(input.description.as_deref().unwrap_or_default()) else {
        return invalid("invalid_description");
    };
    let Some(privacy) = privacy(input.privacy.as_deref().unwrap_or("public")) else {
        return invalid("invalid_privacy");
    };
    let set = match (a.set_id(), input.social_set_id) {
        (Some(own), None) => Some(own),
        (Some(own), Some(id)) if id == own => Some(own),
        (Some(_), _) => return invalid("invalid_set"),
        (None, set) => set,
    };
    let made = async {
        if let Some(id) = set {
            let live = social_sets::Entity::find_by_id(id)
                .filter(social_sets::Column::TeamId.eq(a.team.id))
                .filter(social_sets::Column::DeletedAt.is_null())
                .one(&app.db)
                .await?;
            if live.is_none() {
                return Ok(None);
            }
        }
        let row = post_lists::ActiveModel {
            id: Set(Uuid::now_v7()),
            team_id: Set(a.team.id),
            social_set_id: Set(set),
            name: Set(name),
            description: Set(about),
            privacy: Set(privacy),
            remote_ids: Set(serde_json::json!({})),
            ..Default::default()
        };
        let l = post_lists::Entity::insert(row)
            .exec_with_returning(&app.db)
            .await?;
        Ok::<_, DbErr>(Some(detail(&app.db, a, l).await?))
    };
    match made.await {
        Ok(Some(d)) => (StatusCode::CREATED, Json(d)).into_response(),
        Ok(None) => invalid("invalid_set"),
        Err(e) => internal(e, "list insert"),
    }
}

/// One list with its posts in order.
#[utoipa::path(get, path = "/lists/{id}", tag = "lists",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ListDetail), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show(State(app): State<AppState>, a: Actor, ListId(id): ListId) -> Response {
    get_list(&app, &a, id).await
}

/// The body of `GET /lists/{id}`, shared with the MCP `get-list` tool.
pub async fn get_list(app: &AppState, a: &Actor, id: Uuid) -> Response {
    detail_reply(app, a, id, "list read").await
}

/// A set token may change a team-wide list's items but not the list itself.
fn may_edit(a: &Actor, l: &post_lists::Model) -> bool {
    a.set_id().is_none() || l.social_set_id.is_some()
}

/// Renames a list or changes the description and privacy of its playlists; playlists that
/// exist follow within a minute. A set token cannot change a team-wide list (`403`).
#[utoipa::path(patch, path = "/lists/{id}", tag = "lists",
    security(("session" = []), ("api_token" = [])), request_body = ListEdit,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = ListDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn rename(
    State(app): State<AppState>,
    a: Actor,
    ListId(id): ListId,
    Body(input): Body<ListEdit>,
) -> Response {
    let done = async {
        let Some(l) = find(&app.db, &a, id, false).await? else {
            return Ok(Err(not_found()));
        };
        if !may_edit(&a, &l) {
            return Ok(Err(reply(StatusCode::FORBIDDEN, "forbidden")));
        }
        let Some(name) = input.name.map_or(Some(l.name), |n| list_name(&n)) else {
            return Ok(Err(invalid("invalid_name")));
        };
        let Some(about) = input
            .description
            .map_or(Some(l.description), |d| description(&d))
        else {
            return Ok(Err(invalid("invalid_description")));
        };
        let Some(privacy) = input.privacy.map_or(Some(l.privacy), |p| privacy(&p)) else {
            return Ok(Err(invalid("invalid_privacy")));
        };
        post_lists::Entity::update_many()
            .col_expr(post_lists::Column::Name, name.into())
            .col_expr(post_lists::Column::Description, about.into())
            .col_expr(post_lists::Column::Privacy, privacy.into())
            .col_expr(
                post_lists::Column::UpdatedAt,
                Utc::now().fixed_offset().into(),
            )
            .filter(post_lists::Column::Id.eq(id))
            .filter(visible(&a))
            .exec(&app.db)
            .await?;
        Ok::<_, DbErr>(Ok(()))
    };
    match done.await {
        Ok(Ok(())) => detail_reply(&app, &a, id, "list read").await,
        Ok(Err(res)) => res,
        Err(e) => internal(e, "list rename"),
    }
}

/// Tries a failed playlist of the list again now (it is also tried again by itself, with a
/// growing wait). A playlist deleted on the network is made anew. `404` when the list has no
/// failed playlist on that account. As with a rename, a set token cannot do it on a team-wide
/// list (`403`).
#[utoipa::path(post, path = "/lists/{id}/playlists/{account_id}/retry", tag = "lists",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("account_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = ListDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
async fn retry_playlist(
    State(app): State<AppState>,
    a: Actor,
    ListId(id): ListId,
    AccountParam(account): AccountParam,
) -> Response {
    let done = async {
        match find(&app.db, &a, id, false).await? {
            Some(l) if !may_edit(&a, &l) => Ok(Err(reply(StatusCode::FORBIDDEN, "forbidden"))),
            Some(l) => {
                let set = l.social_set_id.or(a.set_id());
                playlists::retry(&app.db, id, account, set).await.map(Ok)
            }
            None => Ok::<_, DbErr>(Ok(false)),
        }
    };
    match done.await {
        Ok(Err(res)) => res,
        Ok(Ok(true)) => {
            // The round goes on by itself when it takes longer than the answer waits.
            let round = app.clone();
            let run = tokio::spawn(async move {
                if let Err(e) = playlists::tick(&round).await {
                    tracing::warn!(error = %e, "playlists tick failed");
                }
            });
            let _ = tokio::time::timeout(std::time::Duration::from_secs(10), run).await;
            detail_reply(&app, &a, id, "list read").await
        }
        Ok(Ok(false)) => not_found(),
        Err(e) => internal(e, "playlist retry"),
    }
}

/// Deletes a list; its posts stay. A set token cannot delete a team-wide list (`403`).
#[utoipa::path(delete, path = "/lists/{id}", tag = "lists",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy(State(app): State<AppState>, a: Actor, ListId(id): ListId) -> Response {
    let done = async {
        let Some(l) = find(&app.db, &a, id, false).await? else {
            return Ok(Err(not_found()));
        };
        if !may_edit(&a, &l) {
            return Ok(Err(reply(StatusCode::FORBIDDEN, "forbidden")));
        }
        let now = Utc::now().fixed_offset();
        post_lists::Entity::update_many()
            .col_expr(post_lists::Column::DeletedAt, Some(now).into())
            .col_expr(post_lists::Column::UpdatedAt, now.into())
            .filter(post_lists::Column::Id.eq(id))
            .filter(visible(&a))
            .exec(&app.db)
            .await?;
        Ok::<_, DbErr>(Ok(()))
    };
    match done.await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "list delete"),
    }
}

/// Adds a post the caller sees (else `422 invalid_post`) at `position`, appending by default; a
/// post already in the list moves there. A set-tied list only takes its set's posts (`422
/// invalid_set`).
#[utoipa::path(post, path = "/lists/{id}/posts", tag = "lists",
    security(("session" = []), ("api_token" = [])), request_body = AddPost,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = ListDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn add(
    State(app): State<AppState>,
    a: Actor,
    ListId(id): ListId,
    Body(input): Body<AddPost>,
) -> Response {
    add_post(&app, &a, id, input).await
}

/// The body of `POST /lists/{id}/posts`, shared with the MCP `add-post-to-list` tool.
pub async fn add_post(app: &AppState, a: &Actor, id: Uuid, input: AddPost) -> Response {
    let done = async {
        let txn = app.db.begin().await?;
        let Some(post) = posts::find(&txn, a, input.post_id).await? else {
            return Ok(Err(invalid("invalid_post")));
        };
        if let Err(res) = place(&txn, a, id, &post, input.position).await? {
            return Ok(Err(res));
        }
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(()))
    };
    match done.await {
        Ok(Ok(())) => detail_reply(app, a, id, "list read").await,
        Ok(Err(res)) => res,
        Err(e) => internal(e, "list add"),
    }
}

/// Takes a post the caller sees out of the list; the posts after it move up.
#[utoipa::path(delete, path = "/lists/{id}/posts/{post_id}", tag = "lists",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("post_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn remove(
    State(app): State<AppState>,
    a: Actor,
    ListId(id): ListId,
    PostParam(post_id): PostParam,
) -> Response {
    remove_post(&app, &a, id, post_id).await
}

/// The body of `DELETE /lists/{id}/posts/{post_id}`, shared with the MCP
/// `remove-post-from-list` tool.
pub async fn remove_post(app: &AppState, a: &Actor, id: Uuid, post_id: Uuid) -> Response {
    let done = async {
        let txn = app.db.begin().await?;
        if find(&txn, a, id, true).await?.is_none() {
            return Ok(false);
        }
        let mut order = order_of(&txn, a, id).await?;
        let before = order.len();
        order.retain(|(p, seen)| !(*p == post_id && *seen));
        if order.len() == before {
            return Ok(false);
        }
        let ids: Vec<Uuid> = order.into_iter().map(|(p, _)| p).collect();
        rewrite(&txn, id, &ids).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(true)
    };
    match done.await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(e) => internal(e, "list remove"),
    }
}

/// Reorders the list. `post_ids` holds every post of the list the caller sees, each once (else
/// `422 invalid_order`); posts out of a set token's reach keep their places.
#[utoipa::path(put, path = "/lists/{id}/order", tag = "lists",
    security(("session" = []), ("api_token" = [])), request_body = Order,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = ListDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn reorder(
    State(app): State<AppState>,
    a: Actor,
    ListId(id): ListId,
    Body(input): Body<Order>,
) -> Response {
    reorder_list(&app, &a, id, input).await
}

/// The body of `PUT /lists/{id}/order`, shared with the MCP `reorder-list` tool.
pub async fn reorder_list(app: &AppState, a: &Actor, id: Uuid, input: Order) -> Response {
    let done = async {
        let txn = app.db.begin().await?;
        if find(&txn, a, id, true).await?.is_none() {
            return Ok(Err(not_found()));
        }
        let order = order_of(&txn, a, id).await?;
        let mut seen: Vec<Uuid> = order.iter().filter(|o| o.1).map(|o| o.0).collect();
        let mut want = input.post_ids.clone();
        seen.sort_unstable();
        want.sort_unstable();
        if seen != want {
            return Ok(Err(invalid("invalid_order")));
        }
        // The seen slots take the new order; the rest stay put.
        let mut next = input.post_ids.into_iter();
        let ids: Vec<Uuid> = order
            .into_iter()
            .map(|(p, s)| if s { next.next().unwrap_or(p) } else { p })
            .collect();
        rewrite(&txn, id, &ids).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(()))
    };
    match done.await {
        Ok(Ok(())) => detail_reply(app, a, id, "list read").await,
        Ok(Err(res)) => res,
        Err(e) => internal(e, "list reorder"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list, create))
        .routes(routes!(show, rename, destroy))
        .routes(routes!(add))
        .routes(routes!(remove))
        .routes(routes!(reorder))
        .routes(routes!(retry_playlist))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::get("/v1/lists", V1, list),
        Route::get("/v1/lists/{id}", V1, show),
        Route::post("/v1/lists", V1, create),
        Route::patch("/v1/lists/{id}", V1, rename),
        Route::post(
            "/v1/lists/{id}/playlists/{account_id}/retry",
            V1,
            retry_playlist,
        ),
        Route::delete("/v1/lists/{id}", V1, destroy),
        Route::post("/v1/lists/{id}/posts", V1, add),
        Route::delete("/v1/lists/{id}/posts/{post_id}", V1, remove),
        Route::put("/v1/lists/{id}/order", V1, reorder),
    ]
}
