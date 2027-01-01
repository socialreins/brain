//! Social sets of the current team: groups of connected accounts. Members list them; owners and
//! admins create, rename, delete and restore them. The default set holds every account and
//! cannot be deleted; it can be renamed. A deleted set keeps its account links and can be
//! restored for 30 days, then `scheduler` purges it. The list takes an API token too; a set token
//! sees only its own set. Deleting a set revokes its set tokens for good.
use crate::http::extract::State;
use std::collections::HashMap;

use crate::database::{ConnectionTrait, DbErr};
use axum::{
    extract::{rejection::QueryRejection, Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, Utc};
use laravel::db;
use laravel::model::{create, update};
use laravel::time::Timestamp;
use socialreins_core::team;
use uuid::Uuid;

use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::queue;
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::social_sets::{ListQuery, SetName};
use crate::http::resources::social_sets::SocialSet;
use crate::http::resources::waitlist::Error;
use crate::jobs::purges::RESTORE_DAYS;
use crate::services::team_turn::team_turn;
use crate::{
    models::{
        chrono_of, db_err, timestamp_of, Membership, SocialAccount, SocialSet as SocialSetRow,
    },
    state::AppState,
};

/// Most live sets one team holds.
const MAX_LIVE_SETS: u64 = 50;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn name_taken(e: &laravel::Error) -> bool {
    db::is_unique_violation(e)
}

fn restorable_since() -> Timestamp {
    timestamp_of(Utc::now() - Duration::days(RESTORE_DAYS))
}

async fn sets_json(
    db: &impl ConnectionTrait,
    sets: Vec<SocialSetRow>,
) -> Result<Vec<SocialSet>, DbErr> {
    let ids: Vec<Uuid> = sets.iter().map(|s| s.id).collect();
    let mut accounts: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (set, account) in Membership::accounts_of(db, &ids).await? {
        accounts.entry(set).or_default().push(account);
    }
    let mut queues = queue::zones(&ids).await?;
    Ok(sets
        .into_iter()
        .map(|s| {
            let account_ids = accounts.remove(&s.id).unwrap_or_default();
            // As `GET /social-sets/{id}/queue` answers it: a deleted set's queue is a 404 there.
            let (time_zone, slot_count) = match s.deleted_at {
                Some(_) => (None, None),
                None => queues
                    .remove(&s.id)
                    .map_or((Some("UTC".to_owned()), Some(0)), |(zone, slots)| {
                        (Some(zone), Some(slots))
                    }),
            };
            SocialSet {
                id: s.id,
                name: s.name,
                is_default: s.is_default,
                account_count: account_ids.len(),
                account_ids,
                time_zone,
                slot_count,
                created_at: chrono_of(s.created_at),
                deleted_at: s.deleted_at.map(chrono_of),
            }
        })
        .collect())
}

async fn one_json(db: &impl ConnectionTrait, set: SocialSetRow) -> Result<SocialSet, DbErr> {
    let mut list = sets_json(db, vec![set]).await?;
    list.pop()
        .ok_or_else(|| DbErr::RecordNotFound("set vanished".into()))
}

/// Locks the team row, so concurrent creates and restores cannot pass the live set cap.
async fn live_count_locked(team_id: Uuid) -> laravel::Result<u64> {
    db::query!("SELECT 1 FROM teams WHERE id = {team_id} FOR UPDATE")
        .select()
        .await?;
    SocialSetRow::query()
        .filter(SocialSetRow::team_id.eq(team_id))
        .filter(SocialSetRow::deleted_at.is_null())
        .count()
        .await
}

/// The current team's live sets, the default set first, then oldest first, with their accounts. With
/// `?deleted=true`, the deleted sets that can still be restored, newest deletion first.
#[utoipa::path(get, path = "/social-sets", tag = "social-sets", params(ListQuery),
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = [SocialSet]), (status = 401, body = Error),
        (status = 422, body = Error)))]
pub async fn list(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<ListQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    list_sets(&app, &a, q).await
}

/// The body of `GET /social-sets`, shared with the MCP `list-social-sets` tool.
pub async fn list_sets(app: &AppState, a: &Actor, q: ListQuery) -> Response {
    let found = async {
        let mut base = SocialSetRow::query().filter(SocialSetRow::team_id.eq(a.team.id));
        if let Some(own) = a.set_id() {
            base = base.filter(SocialSetRow::id.eq(own));
        }
        let sets = if q.deleted {
            base.filter(SocialSetRow::deleted_at.gt(restorable_since()))
                .order_by(SocialSetRow::deleted_at.desc())
        } else {
            base.filter(SocialSetRow::deleted_at.is_null())
                .order_by(SocialSetRow::is_default.desc())
                .order_by(SocialSetRow::created_at.asc())
        }
        .order_by(SocialSetRow::id.asc())
        .get()
        .await
        .map_err(db_err)?;
        let mut sets = sets_json(&app.db, sets).await?;
        if !a.sees_youtube() {
            let hidden: Vec<Uuid> = SocialAccount::query()
                .filter(SocialAccount::team_id.eq(a.team.id))
                .filter(SocialAccount::provider.eq("youtube"))
                .get()
                .await
                .map_err(db_err)?
                .into_iter()
                .map(|s| s.id)
                .collect();
            for set in &mut sets {
                set.account_ids.retain(|id| !hidden.contains(id));
                set.account_count = set.account_ids.len();
            }
        }
        Ok::<_, DbErr>(sets)
    };
    match found.await {
        Ok(sets) => Json(sets).into_response(),
        Err(e) => internal(e, "social set list"),
    }
}

/// Creates a set. Owners and admins; at most 50 live sets per team.
#[utoipa::path(post, path = "/social-sets", tag = "social-sets", request_body = SetName,
    responses((status = 201, body = SocialSet), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error)))]
pub async fn create(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<SetName>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let Some(name) = team::name(&body.name) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name");
    };
    let team_id = t.team.id;
    let _turn = match team_turn(team_id).await {
        Ok(turn) => turn,
        Err(e) => return internal(e, "social set insert"),
    };
    let made = db::transaction(async |_| {
        if live_count_locked(team_id).await? >= MAX_LIVE_SETS {
            return Ok(None);
        }
        let set = create!(SocialSetRow {
            id: Uuid::now_v7(),
            team_id,
            name,
            is_default: false,
        })
        .await?;
        Ok(Some(set))
    });
    match made.await {
        Ok(Some(set)) => match one_json(&app.db, set).await {
            Ok(json) => (StatusCode::CREATED, Json(json)).into_response(),
            Err(e) => internal(e, "social set read"),
        },
        Ok(None) => reply(StatusCode::CONFLICT, "too_many_sets"),
        Err(e) if name_taken(&e) => reply(StatusCode::CONFLICT, "name_taken"),
        Err(e) => internal(e, "social set insert"),
    }
}

/// Renames a live set, the default set included. Owners and admins.
#[utoipa::path(patch, path = "/social-sets/{id}", tag = "social-sets", request_body = SetName,
    params(("id" = Uuid, Path)),
    responses((status = 200, body = SocialSet), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn rename(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(body): Body<SetName>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let Some(name) = team::name(&body.name) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name");
    };
    let team_id = t.team.id;
    let renamed = async {
        // One statement, so a concurrent delete cannot slip between a check and the write.
        let done = update!(SocialSetRow::query()
            .filter(SocialSetRow::id.eq(id))
            .filter(SocialSetRow::team_id.eq(team_id))
            .filter(SocialSetRow::deleted_at.is_null()) { name })
        .await?;
        if done == 0 {
            return Ok(None);
        }
        SocialSetRow::live(team_id, id).await
    };
    match renamed.await {
        Ok(Some(set)) => match one_json(&app.db, set).await {
            Ok(json) => Json(json).into_response(),
            Err(e) => internal(e, "social set rename"),
        },
        Ok(None) => not_found(),
        Err(e) if name_taken(&e) => reply(StatusCode::CONFLICT, "name_taken"),
        Err(e) => internal(e, "social set rename"),
    }
}

/// Deletes a set, restorable for 30 days. Owners and admins, with a sign-in from the last 10
/// minutes (else `403 reauth_required`). The default set cannot go (`409 default_set`). Revokes
/// the API tokens limited to the set; a restore does not bring them back. Its scheduled posts
/// fail, saying the set was deleted, and a restore does not schedule them again. Thirty days on,
/// the purge deletes the set with all its posts. Any body is ignored.
#[utoipa::path(delete, path = "/social-sets/{id}", tag = "social-sets",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn destroy(_: FromWeb, t: InTeam, Path(id): Path<Uuid>) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    match SocialSetRow::live(t.team.id, id).await {
        Ok(Some(s)) if s.is_default => return reply(StatusCode::CONFLICT, "default_set"),
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "social set lookup"),
    }
    if !t.current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let deleted = db::transaction(async |_| {
        let gone = db::query!(
            "UPDATE social_sets SET deleted_at = now(), updated_at = now() \
             WHERE id = {id} AND NOT is_default AND deleted_at IS NULL"
        )
        .update()
        .await?;
        if gone != 1 {
            return Ok(false);
        }
        let reason = crate::services::publish::SET_DELETED;
        db::query!(
            "UPDATE posts SET status = 'failed', error = {reason}, repeat = NULL, updated_at = now() \
             WHERE social_set_id = {id} AND status = 'scheduled'"
        )
        .update()
        .await?;
        db::query!(
            "UPDATE api_tokens SET revoked_at = now() WHERE social_set_id = {id} AND revoked_at IS NULL"
        )
        .update()
        .await?;
        Ok(true)
    });
    match deleted.await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(),
        Err(e) => internal(e, "social set delete"),
    }
}

/// Restores a set deleted within the last 30 days, with its accounts. Owners and admins. Its
/// name must be free again (`409 name_taken`) and the team under 50 live sets.
#[utoipa::path(post, path = "/social-sets/{id}/restore", tag = "social-sets",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = SocialSet), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn restore(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let team_id = t.team.id;
    let _turn = match team_turn(team_id).await {
        Ok(turn) => turn,
        Err(e) => return internal(e, "social set restore"),
    };
    let restored = db::transaction(async |_| {
        let count = live_count_locked(team_id).await?;
        let since = restorable_since();
        let found = SocialSetRow::query()
            .filter(SocialSetRow::id.eq(id))
            .filter(SocialSetRow::team_id.eq(team_id))
            .filter(SocialSetRow::deleted_at.gt(since))
            .first()
            .await?;
        let Some(mut set) = found else {
            return Ok(Err(not_found()));
        };
        if count >= MAX_LIVE_SETS {
            return Ok(Err(reply(StatusCode::CONFLICT, "too_many_sets")));
        }
        update!(set {
            deleted_at: None::<Timestamp>
        })
        .await?;
        Ok(Ok(set))
    });
    match restored.await {
        Ok(Ok(set)) => match one_json(&app.db, set).await {
            Ok(json) => Json(json).into_response(),
            Err(e) => internal(e, "social set restore"),
        },
        Ok(Err(res)) => res,
        Err(e) if name_taken(&e) => reply(StatusCode::CONFLICT, "name_taken"),
        Err(e) => internal(e, "social set restore"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(list, create, rename, destroy, restore))]
pub struct Doc;
