//! Tasks: a small team's to-do list next to its inbox. A task holds a title, an optional note, an
//! assignee from the team, an optional due date and, when it came from one, a link to the comment,
//! message or post it was made from. Tasks belong to the team: every member reads, creates, edits
//! and completes them; only the member who made one, an owner or an admin deletes it.
use crate::bridge::{Old, OldBody};
use axum::{
    extract::{rejection::QueryRejection, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde_json::json;
use socialreins_core::team::Role;
use uuid::Uuid;

use crate::http::handlers::api_tokens::{refuses_set_token, Actor};
use crate::http::handlers::auth::{internal, Body};
use crate::http::handlers::idempotency::IDEMPOTENCY;
use crate::http::handlers::waitlist::error;
use crate::http::requests::tasks::{CountsQuery, TaskChange, TaskInput, TaskQuery};
use crate::http::resources::tasks::{Task, TaskCounts, TaskPage};
use crate::http::resources::waitlist::Error;
use crate::{
    models::{inbox_items, posts, tasks, team_user},
    state::AppState,
};

/// Longest title kept, in characters.
const MAX_TITLE: usize = 200;
/// Longest note kept, in characters.
const MAX_NOTES: usize = 5000;
const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;
/// The statuses a task is kept in.
const STATUSES: [&str; 2] = ["open", "done"];
/// The due filters, as the web page's chips and the API's own words.
const DUES: [&str; 4] = ["overdue", "today", "week", "none"];
const ORDERS: [&str; 2] = ["due", "newest"];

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

fn task_json(t: tasks::Model) -> Task {
    Task {
        id: t.id,
        title: t.title,
        notes: t.notes,
        status: t.status,
        assignee_id: t.assignee_id,
        due_at: t.due_at,
        inbox_item_id: t.inbox_item_id,
        post_id: t.post_id,
        created_by: t.created_by,
        created_at: t.created_at,
        updated_at: t.updated_at,
        completed_at: t.completed_at,
    }
}

/// A title, trimmed, 1 to 200 characters.
fn title(raw: &str) -> Option<String> {
    let title = raw.trim();
    (!title.is_empty() && title.chars().count() <= MAX_TITLE).then(|| title.to_owned())
}

/// A note, trimmed; blank is none, and anything over the limit is refused.
fn notes(raw: &str) -> Option<Option<String>> {
    let note = raw.trim();
    if note.is_empty() {
        return Some(None);
    }
    (note.chars().count() <= MAX_NOTES).then(|| Some(note.to_owned()))
}

/// Whether `a` may remove `t`: the member who made it, an owner, an admin, or a token.
fn may_delete(a: &Actor, t: &tasks::Model) -> bool {
    a.token.is_some() || a.role != Role::Member || t.created_by == a.user_id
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
) -> Statement {
    let sql = "SELECT \
        COUNT(*) FILTER (WHERE status = 'open') AS open, \
        COUNT(*) FILTER (WHERE status = 'done') AS done, \
        COUNT(*) FILTER (WHERE status = 'open' AND due_at < $2) AS overdue, \
        COUNT(*) FILTER (WHERE status = 'open' AND due_at >= $3 AND due_at < $4) AS due_today, \
        COUNT(*) FILTER (WHERE status = 'open' AND assignee_id = $5) AS mine_open \
        FROM tasks WHERE team_id = $1";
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
) -> Result<TaskCounts, sea_orm::DbErr> {
    let Some(row) = app
        .db
        .query_one_raw(counts_sql(team, now, from, to, mine))
        .await?
    else {
        return Err(sea_orm::DbErr::RecordNotFound("task counts".to_owned()));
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
    Old(State(app)): Old<State<AppState>>,
    Old(a): Old<Actor>,
    Old(q): Old<Result<Query<CountsQuery>, QueryRejection>>,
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
    match counts_of(&app, a.team.id, now, from, to, a.user_id).await {
        Ok(counts) => Json(counts).into_response(),
        Err(e) => internal(e, "task counts"),
    }
}

/// The team's tasks, the newest or the due first, a page at a time.
#[utoipa::path(get, path = "/tasks", tag = "tasks",
    security(("session" = []), ("api_token" = [])), params(TaskQuery),
    responses((status = 200, body = TaskPage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn index(
    Old(State(app)): Old<State<AppState>>,
    Old(a): Old<Actor>,
    Old(q): Old<Result<Query<TaskQuery>, QueryRejection>>,
) -> Response {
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

    let mut sel = tasks::Entity::find().filter(tasks::Column::TeamId.eq(a.team.id));
    if status != "all" {
        sel = sel.filter(tasks::Column::Status.eq(status));
    }
    if let Some(user) = assignee {
        sel = sel.filter(tasks::Column::AssigneeId.eq(user));
    }
    let today = Utc::now().with_timezone(&tz).date_naive();
    match due {
        "overdue" => sel = sel.filter(tasks::Column::DueAt.lt(Utc::now())),
        "today" => {
            sel = sel
                .filter(tasks::Column::DueAt.gte(day_start(today, tz)))
                .filter(tasks::Column::DueAt.lt(day_start(today.succ_opt().unwrap_or(today), tz)))
        }
        "week" => {
            let end = today + Duration::days(7);
            sel = sel
                .filter(tasks::Column::DueAt.gte(day_start(today, tz)))
                .filter(tasks::Column::DueAt.lt(day_start(end, tz)))
        }
        "none" => sel = sel.filter(tasks::Column::DueAt.is_null()),
        _ => {}
    }
    if let Some(cursor) = q.cursor {
        let after = tasks::Entity::find_by_id(cursor)
            .filter(tasks::Column::TeamId.eq(a.team.id))
            .one(&app.db)
            .await;
        let after = match after {
            Ok(Some(t)) => t,
            Ok(None) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
            Err(e) => return internal(e, "task cursor"),
        };
        let tie = Condition::any()
            .add(tasks::Column::CreatedAt.lt(after.created_at))
            .add(
                Condition::all()
                    .add(tasks::Column::CreatedAt.eq(after.created_at))
                    .add(tasks::Column::Id.lt(after.id)),
            );
        sel = sel.filter(match (order, after.due_at) {
            ("due", Some(at)) => Condition::any()
                .add(tasks::Column::DueAt.is_null())
                .add(tasks::Column::DueAt.gt(at))
                .add(Condition::all().add(tasks::Column::DueAt.eq(at)).add(tie)),
            ("due", None) => Condition::all()
                .add(tasks::Column::DueAt.is_null())
                .add(tie),
            _ => tie,
        });
    }
    let rows = if order == "due" {
        sel.order_by_with_nulls(
            tasks::Column::DueAt,
            sea_orm::Order::Asc,
            sea_orm::sea_query::NullOrdering::Last,
        )
        .order_by_desc(tasks::Column::CreatedAt)
        .order_by_desc(tasks::Column::Id)
    } else {
        sel.order_by_desc(tasks::Column::CreatedAt)
            .order_by_desc(tasks::Column::Id)
    }
    .limit(limit + 1)
    .all(&app.db)
    .await;
    match rows {
        Ok(mut rows) => {
            let more = rows.len() as u64 > limit;
            rows.truncate(limit as usize);
            let next_cursor = more.then(|| rows.last().map(|r| r.id)).flatten();
            let items = rows.into_iter().map(task_json).collect();
            Json(TaskPage { items, next_cursor }).into_response()
        }
        Err(e) => internal(e, "task list"),
    }
}

/// Makes a task, from the web app or from the comment, message or post it came from.
#[utoipa::path(post, path = "/tasks", tag = "tasks",
    security(("session" = []), ("api_token" = [])), request_body = TaskInput,
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Task), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 422, body = Error)))]
pub async fn create(
    Old(State(app)): Old<State<AppState>>,
    Old(a): Old<Actor>,
    OldBody(Body(input)): OldBody<Body<TaskInput>>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let Some(title) = title(&input.title) else {
        return invalid("invalid_task", "title");
    };
    let Some(notes) = input.notes.as_deref().map(notes).unwrap_or(Some(None)) else {
        return invalid("invalid_task", "notes");
    };
    if let Some(user) = input.assignee_id {
        if !member(&app, a.team.id, user).await {
            return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_assignee");
        }
    }
    if let Some(item) = input.inbox_item_id {
        match inbox_items::Entity::find_by_id(item)
            .filter(inbox_items::Column::TeamId.eq(a.team.id))
            .one(&app.db)
            .await
        {
            Ok(Some(_)) => {}
            Ok(None) => return not_found(),
            Err(e) => return internal(e, "task item"),
        }
    }
    if let Some(post) = input.post_id {
        match posts::Entity::find_by_id(post)
            .filter(posts::Column::TeamId.eq(a.team.id))
            .one(&app.db)
            .await
        {
            Ok(Some(_)) => {}
            Ok(None) => return not_found(),
            Err(e) => return internal(e, "task post"),
        }
    }
    let row = tasks::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(a.team.id),
        title: Set(title),
        notes: Set(notes),
        assignee_id: Set(input.assignee_id),
        due_at: Set(input.due_at),
        inbox_item_id: Set(input.inbox_item_id),
        post_id: Set(input.post_id),
        created_by: Set(a.user_id),
        ..Default::default()
    };
    // Giving it to someone new mails them (task_mail), queued with the save.
    let assigned_to = input.assignee_id.filter(|user| Some(*user) != a.user_id);
    let txn = match app.db.begin().await {
        Ok(txn) => txn,
        Err(e) => return internal(e, "task insert"),
    };
    let inserted = match tasks::Entity::insert(row).exec_with_returning(&txn).await {
        Ok(t) => t,
        Err(e) => return internal(e, "task insert"),
    };
    if let Some(user) = assigned_to {
        if let Err(e) =
            crate::mail::task_mail::queue_assigned(&txn, inserted.id, user, a.user_id).await
        {
            return internal(e, "task insert");
        }
    }
    match txn.commit().await {
        Ok(()) => (StatusCode::CREATED, Json(task_json(inserted))).into_response(),
        Err(e) => internal(e, "task insert"),
    }
}

/// Whether `user` is a member of the team.
async fn member(app: &AppState, team: Uuid, user: Uuid) -> bool {
    team_user::Entity::find_by_id((team, user))
        .one(&app.db)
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
    Old(State(app)): Old<State<AppState>>,
    Old(a): Old<Actor>,
    Path(id): Path<Uuid>,
    OldBody(Body(input)): OldBody<Body<TaskChange>>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = match tasks::Entity::find_by_id(id)
        .filter(tasks::Column::TeamId.eq(a.team.id))
        .one(&app.db)
        .await
    {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "task read"),
    };
    let now = Utc::now().fixed_offset();
    let mut row = tasks::ActiveModel {
        id: Set(found.id),
        updated_at: Set(now),
        ..Default::default()
    };
    if let Some(raw) = input.title.as_deref() {
        let Some(title) = title(raw) else {
            return invalid("invalid_task", "title");
        };
        row.title = Set(title);
    }
    if let Some(raw) = input.notes.as_ref() {
        let Some(notes) = raw.as_deref().map(notes).unwrap_or(Some(None)) else {
            return invalid("invalid_task", "notes");
        };
        row.notes = Set(notes);
    }
    // The new person hears about it once, when the assignee really changes to them; assigning
    // it to yourself mails nobody (task_mail).
    let mut assigned = None;
    if let Some(who) = input.assignee_id {
        if let Some(user) = who {
            if !member(&app, a.team.id, user).await {
                return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_assignee");
            }
            if found.assignee_id != Some(user) && a.user_id != Some(user) {
                assigned = Some(user);
            }
        }
        row.assignee_id = Set(who);
    }
    if let Some(due) = input.due_at {
        row.due_at = Set(due);
    }
    if let Some(status) = input.status.as_deref() {
        if !STATUSES.contains(&status) {
            return invalid("invalid_task", "status");
        }
        row.status = Set(status.to_owned());
        // Completing records when; opening it again takes the stamp away. A task that stays
        // done keeps the time it was completed at.
        if status == "done" && found.status != "done" {
            row.completed_at = Set(Some(now));
        } else if status == "open" && found.status != "open" {
            row.completed_at = Set(None);
        }
    }
    let txn = match app.db.begin().await {
        Ok(txn) => txn,
        Err(e) => return internal(e, "task update"),
    };
    let updated = match tasks::Entity::update(row).exec(&txn).await {
        Ok(t) => t,
        Err(e) => return internal(e, "task update"),
    };
    if let Some(user) = assigned {
        if let Err(e) =
            crate::mail::task_mail::queue_assigned(&txn, updated.id, user, a.user_id).await
        {
            return internal(e, "task update");
        }
    }
    match txn.commit().await {
        Ok(()) => Json(task_json(updated)).into_response(),
        Err(e) => internal(e, "task update"),
    }
}

/// Removes a task. The member who made it, an owner or an admin only.
#[utoipa::path(delete, path = "/tasks/{id}", tag = "tasks",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn destroy(
    Old(State(app)): Old<State<AppState>>,
    Old(a): Old<Actor>,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = match tasks::Entity::find_by_id(id)
        .filter(tasks::Column::TeamId.eq(a.team.id))
        .one(&app.db)
        .await
    {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "task read"),
    };
    if !may_delete(&a, &found) {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    match tasks::Entity::delete_by_id(found.id).exec(&app.db).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e, "task delete"),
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
        let stmt = counts_sql(id, now, now, now, Some(id));
        let sql = stmt.sql.as_str();
        assert_eq!(sql.matches("SELECT").count(), 1);
        assert!(!sql.contains(';'));
        assert_eq!(stmt.values.as_ref().map(|v| v.0.len()), Some(5));
    }
}
