//! Tasks: a small team's to-do list next to its inbox. A task holds a title, an optional note, an
//! assignee from the team, an optional due date and, when it came from one, a link to the comment,
//! message or post it was made from. Tasks belong to the team: every member reads, creates, edits
//! and completes them; only the member who made one, an owner or an admin deletes it.
use crate::database::{ConnectionTrait, DbBackend, Statement};
use crate::http::extract::State;
use axum::{
    extract::{rejection::QueryRejection, Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use laravel::db;
use laravel::model::create;
use socialreins_core::team::Role;
use uuid::Uuid;

use crate::http::handlers::api_tokens::{refuses_set_token, Actor};
use crate::http::handlers::auth::{internal, Body};
use crate::http::handlers::idempotency::IDEMPOTENCY;
use crate::http::handlers::waitlist::error;
use crate::http::requests::tasks::{CountsQuery, TaskChange, TaskInput, TaskQuery, STATUSES};
use crate::http::resources::tasks::{Task, TaskCounts, TaskPage};
use crate::http::resources::waitlist::Error;
use crate::{
    models::{chrono_of, db_err, timestamp_of, InboxItem, Post, Task as TaskRow, TeamUser},
    state::AppState,
};

const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;
/// The due filters, as the web page's chips and the API's own words.
const DUES: [&str; 4] = ["overdue", "today", "week", "none"];
const ORDERS: [&str; 2] = ["due", "newest"];

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn task_json(t: TaskRow) -> Task {
    Task {
        id: t.id,
        title: t.title,
        notes: t.notes,
        status: t.status,
        assignee_id: t.assignee_id,
        due_at: t.due_at.map(chrono_of),
        inbox_item_id: t.inbox_item_id,
        post_id: t.post_id,
        created_by: t.created_by,
        created_at: chrono_of(t.created_at),
        updated_at: chrono_of(t.updated_at),
        completed_at: t.completed_at.map(chrono_of),
    }
}

/// Whether `a` may remove `t`: the member who made it, an owner, an admin, or a token.
fn may_delete(a: &Actor, t: &TaskRow) -> bool {
    a.token.is_some() || a.role != Role::Member || t.created_by == a.user_id
}

/// SQL that leaves out, for a token, the tasks that come from YouTube: a comment's words are in
/// the task, and neither it nor a YouTube post is passed on through our API (III.I.15).
const NOT_YOUTUBE: &str = "NOT EXISTS (SELECT 1 FROM inbox_items i \
    WHERE i.id = tasks.inbox_item_id AND i.platform = 'youtube') \
    AND NOT EXISTS (SELECT 1 FROM posts p WHERE p.id = tasks.post_id AND p.platform = 'youtube')";

/// Whether the task is one the caller has: a token has none that comes from YouTube.
async fn shown(app: &AppState, a: &Actor, id: Uuid) -> Result<bool, crate::database::DbErr> {
    if a.sees_youtube() {
        return Ok(true);
    }
    let sql = format!("SELECT 1 FROM tasks WHERE id = $1 AND {NOT_YOUTUBE}");
    let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, [id.into()]);
    Ok(app.db.query_one_raw(stmt).await?.is_some())
}

/// The start of `day` in `tz`, as an instant.
fn day_start(day: NaiveDate, tz: Tz) -> DateTime<Utc> {
    let local = day.and_hms_opt(0, 0, 0).expect("midnight is a time");
    tz.from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(local + Duration::hours(1)))
                .earliest()
        })
        .map(|at| at.to_utc())
        .unwrap_or_else(|| Utc.from_utc_datetime(&local))
}

/// The five counts in one statement over the team's tasks. `now` is the same instant the list
/// judges Overdue by, and `from` and `to` are the reader's today, so a count never disagrees with
/// the length of the list it labels.
fn counts_sql(
    team: Uuid,
    now: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    mine: Option<Uuid>,
    web: bool,
) -> Statement {
    let sql = "SELECT \
        COUNT(*) FILTER (WHERE status = 'open') AS open, \
        COUNT(*) FILTER (WHERE status = 'done') AS done, \
        COUNT(*) FILTER (WHERE status = 'open' AND due_at < $2) AS overdue, \
        COUNT(*) FILTER (WHERE status = 'open' AND due_at >= $3 AND due_at < $4) AS due_today, \
        COUNT(*) FILTER (WHERE status = 'open' AND assignee_id = $5) AS mine_open \
        FROM tasks WHERE team_id = $1";
    let sql = if web {
        sql.to_owned()
    } else {
        format!("{sql} AND {NOT_YOUTUBE}")
    };
    Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        vec![team.into(), now.into(), from.into(), to.into(), mine.into()],
    )
}

/// The counts, read in the one statement above.
async fn counts_of(
    app: &AppState,
    team: Uuid,
    now: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    mine: Option<Uuid>,
    web: bool,
) -> Result<TaskCounts, crate::database::DbErr> {
    let Some(row) = app
        .db
        .query_one_raw(counts_sql(team, now, from, to, mine, web))
        .await?
    else {
        return Err(crate::database::DbErr::RecordNotFound(
            "task counts".to_owned(),
        ));
    };
    Ok(TaskCounts {
        open: row.try_get("", "open")?,
        done: row.try_get("", "done")?,
        overdue: row.try_get("", "overdue")?,
        due_today: row.try_get("", "due_today")?,
        mine_open: row.try_get("", "mine_open")?,
    })
}

/// The numbers beside the Tasks chips, so a chip says how many tasks it opens without asking for
/// the list itself.
#[utoipa::path(get, path = "/tasks/counts", tag = "tasks",
    security(("session" = []), ("api_token" = [])), params(CountsQuery),
    responses((status = 200, body = TaskCounts), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn counts(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<CountsQuery>, QueryRejection>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let tz = match q.tz.as_deref() {
        Some(zone) => match zone.parse::<Tz>() {
            Ok(tz) => tz,
            Err(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_time_zone"),
        },
        None => Tz::UTC,
    };
    let now = Utc::now();
    let today = now.with_timezone(&tz).date_naive();
    let from = day_start(today, tz);
    let to = day_start(today.succ_opt().unwrap_or(today), tz);
    let web = a.sees_youtube();
    match counts_of(&app, a.team.id, now, from, to, a.user_id, web).await {
        Ok(counts) => Json(counts).into_response(),
        Err(e) => internal(e, "task counts"),
    }
}

/// The team's tasks, the newest or the due first, a page at a time.
#[utoipa::path(get, path = "/tasks", tag = "tasks",
    security(("session" = []), ("api_token" = [])), params(TaskQuery),
    responses((status = 200, body = TaskPage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn index(a: Actor, q: Result<Query<TaskQuery>, QueryRejection>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let status = q.status.as_deref().unwrap_or("open");
    if status != "all" && !STATUSES.contains(&status) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let due = q.due.as_deref().unwrap_or("all");
    if due != "all" && !DUES.contains(&due) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let order = q.order.as_deref().unwrap_or("due");
    if !ORDERS.contains(&order) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let limit = q.limit.unwrap_or(PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let tz = match q.tz.as_deref() {
        Some(zone) => match zone.parse::<Tz>() {
            Ok(tz) => tz,
            Err(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_time_zone"),
        },
        None => Tz::UTC,
    };
    let assignee = match q.assignee.as_deref() {
        Some("me") => match a.user_id {
            Some(user) => Some(user),
            // A token has no person to mean.
            None => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
        },
        Some(id) => match id.parse::<Uuid>() {
            Ok(user) => Some(user),
            Err(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
        },
        None => None,
    };

    let mut sel = TaskRow::query().filter(TaskRow::team_id.eq(a.team.id));
    if !a.sees_youtube() {
        sel = sel.filter(db::raw!(
            "NOT EXISTS (SELECT 1 FROM inbox_items i \
            WHERE i.id = tasks.inbox_item_id AND i.platform = 'youtube') \
            AND NOT EXISTS (SELECT 1 FROM posts p \
            WHERE p.id = tasks.post_id AND p.platform = 'youtube')"
        ));
    }
    if status != "all" {
        sel = sel.filter(TaskRow::status.eq(status));
    }
    if let Some(user) = assignee {
        sel = sel.filter(TaskRow::assignee_id.eq(user));
    }
    let today = Utc::now().with_timezone(&tz).date_naive();
    match due {
        "overdue" => sel = sel.filter(TaskRow::due_at.lt(timestamp_of(Utc::now()))),
        "today" => {
            let (from, to) = (
                day_start(today, tz),
                day_start(today.succ_opt().unwrap_or(today), tz),
            );
            sel = sel.filter(
                TaskRow::due_at.ge(timestamp_of(from)) & TaskRow::due_at.lt(timestamp_of(to)),
            )
        }
        "week" => {
            let end = today + Duration::days(7);
            let (from, to) = (day_start(today, tz), day_start(end, tz));
            sel = sel.filter(
                TaskRow::due_at.ge(timestamp_of(from)) & TaskRow::due_at.lt(timestamp_of(to)),
            )
        }
        "none" => sel = sel.filter(TaskRow::due_at.is_null()),
        _ => {}
    }
    if let Some(cursor) = q.cursor {
        let after = TaskRow::query()
            .filter(TaskRow::id.eq(cursor) & TaskRow::team_id.eq(a.team.id))
            .first()
            .await;
        let after = match after {
            Ok(Some(t)) => t,
            Ok(None) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
            Err(e) => return internal(db_err(e), "task cursor"),
        };
        let tie = TaskRow::created_at.lt(after.created_at)
            | (TaskRow::created_at.eq(after.created_at) & TaskRow::id.lt(after.id));
        sel = sel.filter(match (order, after.due_at) {
            ("due", Some(at)) => {
                TaskRow::due_at.is_null() | TaskRow::due_at.gt(at) | (TaskRow::due_at.eq(at) & tie)
            }
            ("due", None) => TaskRow::due_at.is_null() & tie,
            _ => tie,
        });
    }
    let rows = if order == "due" {
        // Undated tasks last: a missing date sorts as the end of time.
        sel.order_by(db::raw!("COALESCE(due_at, 'infinity'::timestamptz)").asc())
            .order_by(TaskRow::created_at.desc())
            .order_by(TaskRow::id.desc())
    } else {
        sel.order_by(TaskRow::created_at.desc())
            .order_by(TaskRow::id.desc())
    }
    .limit(limit + 1)
    .get()
    .await;
    match rows {
        Ok(mut rows) => {
            let more = rows.len() as u64 > limit;
            rows.truncate(limit as usize);
            let next_cursor = more.then(|| rows.last().map(|r| r.id)).flatten();
            let items = rows.into_iter().map(task_json).collect();
            Json(TaskPage { items, next_cursor }).into_response()
        }
        Err(e) => internal(db_err(e), "task list"),
    }
}

/// Makes a task, from the web app or from the comment, message or post it came from.
#[utoipa::path(post, path = "/tasks", tag = "tasks",
    security(("session" = []), ("api_token" = [])), request_body = TaskInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Task), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 422, body = Error)))]
pub async fn create(a: Actor, Body(input): Body<TaskInput>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let (title, notes) = match input.validated() {
        Ok(clean) => clean,
        Err(invalid) => return invalid.into_response(),
    };
    if let Some(user) = input.assignee_id {
        if !member(a.team.id, user).await {
            return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_assignee");
        }
    }
    if let Some(item) = input.inbox_item_id {
        match InboxItem::of_team(a.team.id, item).await.map_err(db_err) {
            Ok(Some(i)) if a.sees_youtube() || i.platform != "youtube" => {}
            Ok(_) => return not_found(),
            Err(e) => return internal(e, "task item"),
        }
    }
    if let Some(post) = input.post_id {
        match Post::of_team(a.team.id, post).await.map_err(db_err) {
            Ok(Some(p)) if a.sees_youtube() || p.platform != "youtube" => {}
            Ok(_) => return not_found(),
            Err(e) => return internal(e, "task post"),
        }
    }
    // Giving it to someone new mails them (task_mail), queued with the save.
    let assigned_to = input.assignee_id.filter(|user| Some(*user) != a.user_id);
    let (id, team, by) = (Uuid::now_v7(), a.team.id, a.user_id);
    let (assignee, due) = (input.assignee_id, input.due_at.map(timestamp_of));
    let (item, post) = (input.inbox_item_id, input.post_id);
    let saved = db::transaction(async |_| {
        create!(TaskRow {
            id,
            team_id: team,
            title,
            notes,
            assignee_id: assignee,
            due_at: due,
            inbox_item_id: item,
            post_id: post,
            created_by: by,
        })
        .await?;
        if let Some(user) = assigned_to {
            crate::mail::task_mail::queue_assigned(id, user, by).await?;
        }
        TaskRow::find(id).await
    })
    .await;
    match saved {
        Ok(Some(t)) => (StatusCode::CREATED, Json(task_json(t))).into_response(),
        Ok(None) => internal(
            crate::database::DbErr::RecordNotFound("task".into()),
            "task insert",
        ),
        Err(e) => internal(db_err(e), "task insert"),
    }
}

/// Whether `user` is a member of the team.
async fn member(team: Uuid, user: Uuid) -> bool {
    TeamUser::query()
        .filter(TeamUser::team_id.eq(team) & TeamUser::user_id.eq(user))
        .first()
        .await
        .ok()
        .flatten()
        .is_some()
}

/// Changes a task's title, notes, assignee, due date or status. Completing it sets
/// `completed_at`; opening it again clears it.
#[utoipa::path(patch, path = "/tasks/{id}", tag = "tasks",
    security(("session" = []), ("api_token" = [])), request_body = TaskChange,
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Task), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 422, body = Error)))]
pub async fn update(
    State(app): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    Body(input): Body<TaskChange>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = match TaskRow::query()
        .filter(TaskRow::id.eq(id) & TaskRow::team_id.eq(a.team.id))
        .first()
        .await
    {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => return internal(db_err(e), "task read"),
    };
    match shown(&app, &a, id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(e) => return internal(e, "task read"),
    }
    let now = laravel::now();
    let (was_assignee, was_status) = (found.assignee_id, found.status.clone());
    let mut found = found;
    let mut row = found.update();
    let clean = match input.validated() {
        Ok(clean) => clean,
        Err(invalid) => return invalid.into_response(),
    };
    if let Some(title) = clean.title {
        row = row.title(title);
    }
    if let Some(notes) = clean.notes {
        row = row.notes(notes);
    }
    // The new person hears about it once, when the assignee really changes to them; assigning
    // it to yourself mails nobody (task_mail).
    let mut assigned = None;
    if let Some(who) = input.assignee_id {
        if let Some(user) = who {
            if !member(a.team.id, user).await {
                return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_assignee");
            }
            if was_assignee != Some(user) && a.user_id != Some(user) {
                assigned = Some(user);
            }
        }
        row = row.assignee_id(who);
    }
    if let Some(due) = input.due_at {
        row = row.due_at(due.map(timestamp_of));
    }
    if let Some(status) = clean.status {
        row = row.status(status.to_owned());
        // Completing records when; opening it again takes the stamp away. A task that stays
        // done keeps the time it was completed at.
        if status == "done" && was_status != "done" {
            row = row.completed_at(Some(now));
        } else if status == "open" && was_status != "open" {
            row = row.completed_at(None::<laravel::time::Timestamp>);
        }
    }
    let by = a.user_id;
    let saved = db::transaction(async |_| {
        row.await?;
        if let Some(user) = assigned {
            crate::mail::task_mail::queue_assigned(id, user, by).await?;
        }
        TaskRow::find(id).await
    })
    .await;
    match saved {
        Ok(Some(t)) => Json(task_json(t)).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(db_err(e), "task update"),
    }
}

/// Removes a task. The member who made it, an owner or an admin only.
#[utoipa::path(delete, path = "/tasks/{id}", tag = "tasks",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn destroy(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = match TaskRow::query()
        .filter(TaskRow::id.eq(id) & TaskRow::team_id.eq(a.team.id))
        .first()
        .await
    {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => return internal(db_err(e), "task read"),
    };
    match shown(&app, &a, id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(e) => return internal(e, "task read"),
    }
    if !may_delete(&a, &found) {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    match TaskRow::query()
        .filter(TaskRow::id.eq(found.id))
        .delete()
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(db_err(e), "task delete"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(counts, index, create, update, destroy))]
pub struct Doc;

#[cfg(test)]
mod tests {
    use super::*;

    /// All five numbers in one statement, so a chip is not a query each.
    #[test]
    fn the_counts_are_one_statement() {
        let now = Utc::now();
        let id = Uuid::now_v7();
        let stmt = counts_sql(id, now, now, now, Some(id), true);
        let sql = stmt.sql.as_str();
        assert_eq!(sql.matches("SELECT").count(), 1);
        assert!(!sql.contains(';'));
        assert_eq!(stmt.values.len(), 5);
    }
}
