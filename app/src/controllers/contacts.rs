//! Contacts of the current team: the people who wrote to its accounts, one per platform and
//! author id, made and kept up by the inbox (`inbox::store`). A team can also import a
//! spreadsheet (`POST /contacts/import`): a row has no network, so it is one contact of the
//! platform `import`, matched to an existing contact by handle in any case. Every member reads
//! them and writes their notes and tags, as with inbox items; owners and admins delete one.
//! `opted_out` keeps a contact out of broadcasts (`crate::broadcasts`). Like the inbox,
//! these routes take a session only.
use std::collections::HashSet;

use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset, SecondsFormat};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, QueryOrder,
    QueryResult, QuerySelect, Statement, TransactionTrait, Value,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::numbered::{ContactId, ID_PARAM};

use super::{
    auth::{internal, Body, FromWeb},
    billing::plan_limit,
    inbox::{items_json, tags_of, Item},
    teams::{present, InTeam},
    waitlist::{error, Error},
};
use crate::{
    billing::{self, Limit},
    inbox::{self, MAX_TAGS},
    models::inbox_items,
    state::AppState,
};

const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;
const MAX_NOTES: usize = 2000;
/// Items in a contact's `recent`.
const RECENT: u64 = 20;
/// Rows one import takes.
const MAX_IMPORT: usize = 2000;
const MAX_HANDLE_CHARS: usize = 100;

#[derive(Serialize, ToSchema)]
pub struct Contact {
    pub id: Uuid,
    /// The contact's number, unique over every team: the address web pages use. Every `{id}` of a
    /// contact route takes it as well as `id`.
    pub number: i64,
    pub platform: String,
    /// The platform's id of the person, e.g. a Bluesky DID.
    pub external_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    /// Kept from an import; no inbox item sets it.
    pub email: Option<String>,
    pub avatar_url: Option<String>,
    /// By name.
    pub tags: Vec<String>,
    pub notes: Option<String>,
    /// Never sent a broadcast: they wrote `stop` or `unsubscribe` (`start` clears it), or a
    /// member set it. Automations do not look at it. It is kept for the person, so it outlives
    /// a deleted contact.
    pub opted_out: bool,
    /// When their oldest and newest stored inbox items came.
    pub first_seen_at: DateTime<FixedOffset>,
    pub last_seen_at: DateTime<FixedOffset>,
    /// Their inbox items, of every kind.
    pub items_count: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ContactDetail {
    #[serde(flatten)]
    pub contact: Contact,
    /// Their 20 latest inbox items, newest first.
    pub recent: Vec<Item>,
}

#[derive(Serialize, ToSchema)]
pub struct ContactPage {
    /// Newest `last_seen_at` first.
    pub items: Vec<Contact>,
    /// Pass as `cursor` for the next page, as it is; `null` on the last.
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
pub struct ContactQuery {
    /// Case-insensitive search in the handle and display name, 1 to 100 characters after
    /// trimming.
    pub q: Option<String>,
    /// Only contacts with this tag.
    pub tag: Option<String>,
    /// e.g. `bluesky`.
    pub platform: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Only contacts who wrote to any of these accounts (the picked set's), up to 100 account
    /// ids, comma separated. A contact counts when it has an inbox item on one of them.
    pub account_ids: Option<String>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactChange {
    /// At most 2000 characters; `null` or blank clears them. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub notes: Option<Option<String>>,
    /// Replaces the set: at most 20, each 1 to 30 characters after trimming and lowercasing,
    /// no commas or control characters. Absent: unchanged.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Keeps the contact out of every broadcast. Every member sets it; only owners and admins
    /// clear it. Absent: unchanged.
    #[serde(default)]
    pub opted_out: Option<bool>,
}

#[derive(Serialize, ToSchema)]
pub struct TagCount {
    pub tag: String,
    /// Contacts of the team that have it.
    pub count: i64,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

/// `422 {"error": "invalid_contact", "field": field}`.
fn invalid(field: &str) -> Response {
    let body = json!({"error": "invalid_contact", "field": field});
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

fn stmt(sql: String, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

const SELECT: &str = "SELECT c.*, EXISTS (SELECT 1 FROM contact_opt_outs o \
    WHERE o.team_id = c.team_id AND o.platform = c.platform \
    AND o.external_id = c.external_id) AS opted_out, (SELECT count(*) FROM inbox_items i \
    WHERE i.contact_id = c.id) AS items_count FROM contacts c WHERE c.team_id = $1";

/// The rows of `SELECT` as contacts, with their tags.
async fn contacts_json(
    db: &impl ConnectionTrait,
    rows: Vec<QueryResult>,
) -> Result<Vec<Contact>, DbErr> {
    let ids = rows
        .iter()
        .map(|r| r.try_get::<Uuid>("", "id"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut tags = tags_of(db, ids.iter().copied()).await?;
    rows.iter()
        .zip(ids)
        .map(|(r, id)| {
            Ok(Contact {
                id,
                number: r.try_get("", "number")?,
                platform: r.try_get("", "platform")?,
                external_id: r.try_get("", "external_id")?,
                handle: r.try_get("", "handle")?,
                display_name: r.try_get("", "display_name")?,
                email: r.try_get("", "email")?,
                avatar_url: r.try_get("", "avatar_url")?,
                tags: tags.remove(&id).unwrap_or_default(),
                notes: r.try_get("", "notes")?,
                opted_out: r.try_get("", "opted_out")?,
                first_seen_at: r.try_get("", "first_seen_at")?,
                last_seen_at: r.try_get("", "last_seen_at")?,
                items_count: r.try_get("", "items_count")?,
            })
        })
        .collect()
}

async fn find(db: &impl ConnectionTrait, team: Uuid, id: Uuid) -> Result<Option<Contact>, DbErr> {
    let sql = format!("{SELECT} AND c.id = $2");
    let rows = db
        .query_all_raw(stmt(sql, vec![team.into(), id.into()]))
        .await?;
    Ok(contacts_json(db, rows).await?.pop())
}

/// Where a page ended: a contact's `last_seen_at` as it was then, and its id. The cursor holds
/// both, so a contact seen again between two pages moves no page boundary.
type Seen = (DateTime<FixedOffset>, Uuid);

fn cursor_of(c: &Contact) -> String {
    let at = c.last_seen_at.to_rfc3339_opts(SecondsFormat::Micros, true);
    URL_SAFE_NO_PAD.encode(format!("{at}|{}", c.id))
}

fn seen_of(cursor: &str) -> Option<Seen> {
    let raw = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (at, id) = raw.split_once('|')?;
    Some((DateTime::parse_from_rfc3339(at).ok()?, id.parse().ok()?))
}

/// What narrows a page of contacts.
#[derive(Default)]
pub struct Narrow<'a> {
    pub q: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub platform: Option<&'a str>,
    /// Only contacts with an inbox item on one of these accounts.
    pub accounts: Option<&'a [Uuid]>,
    /// The `last_seen_at` and id of the last contact of the page before.
    pub cursor: Option<Seen>,
}

/// The SQL for one page of a team's contacts, newest `last_seen_at` first; fetches `limit + 1`
/// rows to tell whether another page follows.
pub fn contacts_sql(team: Uuid, n: &Narrow<'_>, limit: u64) -> Statement {
    let mut values: Vec<Value> = vec![team.into()];
    let mut sql = String::from(SELECT);
    if let Some(q) = n.q {
        values.push(format!("%{}%", inbox::escape_like(q)).into());
        let p = values.len();
        sql += &format!(" AND (c.handle ILIKE ${p} OR c.display_name ILIKE ${p})");
    }
    if let Some(tag) = n.tag {
        values.push(tag.to_owned().into());
        sql += &format!(
            " AND EXISTS (SELECT 1 FROM contact_tags t WHERE t.contact_id = c.id \
             AND t.tag = ${})",
            values.len()
        );
    }
    if let Some(platform) = n.platform {
        values.push(platform.to_owned().into());
        sql += &format!(" AND c.platform = ${}", values.len());
    }
    if let Some(accounts) = n.accounts {
        values.push(accounts.to_vec().into());
        sql += &format!(
            " AND EXISTS (SELECT 1 FROM inbox_items i WHERE i.contact_id = c.id \
             AND i.social_account_id = ANY(${}))",
            values.len()
        );
    }
    if let Some((seen, id)) = n.cursor {
        values.extend([seen.into(), id.into()]);
        let p = values.len();
        sql += &format!(" AND (c.last_seen_at, c.id) < (${}, ${p})", p - 1);
    }
    values.push(((limit + 1) as i64).into());
    sql += &format!(
        " ORDER BY c.last_seen_at DESC, c.id DESC LIMIT ${}",
        values.len()
    );
    stmt(sql, values)
}

/// The team's contacts, newest `last_seen_at` first, a page at a time.
#[utoipa::path(get, path = "/contacts", tag = "contacts", params(ContactQuery),
    responses((status = 200, body = ContactPage), (status = 401, body = Error),
        (status = 422, body = Error)))]
async fn list(
    State(app): State<AppState>,
    t: InTeam,
    q: Result<Query<ContactQuery>, QueryRejection>,
) -> Response {
    let bad = || reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    let Ok(Query(q)) = q else {
        return bad();
    };
    let limit = q.limit.unwrap_or(PAGE);
    let search = q.q.as_deref().map(str::trim);
    let search_ok = search.is_none_or(|s| (1..=100).contains(&s.chars().count()));
    let tag = q.tag.as_deref().map(inbox::tag);
    let tag_ok = tag.as_ref().is_none_or(Option::is_some);
    let platform_ok = q
        .platform
        .as_deref()
        .is_none_or(|p| inbox::PLATFORMS.contains(&p));
    let cursor = q.cursor.as_deref().map(seen_of);
    let cursor_ok = cursor.is_none_or(|c| c.is_some());
    // Up to 100 account ids, comma separated; an empty value is no filter.
    let accounts = q.account_ids.as_deref().map(|t| {
        t.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(|a| a.parse::<Uuid>().ok())
            .collect::<Option<Vec<Uuid>>>()
            .filter(|a| a.len() <= 100)
    });
    let accounts_ok = accounts.as_ref().is_none_or(Option::is_some);
    if !search_ok
        || !tag_ok
        || !platform_ok
        || !cursor_ok
        || !accounts_ok
        || !(1..=MAX_PAGE).contains(&limit)
    {
        return bad();
    }
    let accounts = accounts.flatten().filter(|a| !a.is_empty());
    let tag = tag.flatten();
    let narrow = Narrow {
        q: search,
        tag: tag.as_deref(),
        platform: q.platform.as_deref(),
        accounts: accounts.as_deref(),
        cursor: cursor.flatten(),
    };
    let found = async {
        let mut rows = app
            .db
            .query_all_raw(contacts_sql(t.team.id, &narrow, limit))
            .await?;
        let more = rows.len() as u64 > limit;
        rows.truncate(limit as usize);
        let items = contacts_json(&app.db, rows).await?;
        let next_cursor = more.then(|| items.last().map(cursor_of)).flatten();
        Ok::<_, DbErr>(ContactPage { items, next_cursor })
    };
    match found.await {
        Ok(page) => Json(page).into_response(),
        Err(e) => internal(e, "contact list"),
    }
}

/// One contact with its 20 latest inbox items.
#[utoipa::path(get, path = "/contacts/{id}", tag = "contacts", params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ContactDetail), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show(State(app): State<AppState>, t: InTeam, ContactId(id): ContactId) -> Response {
    let found = async {
        let Some(contact) = find(&app.db, t.team.id, id).await? else {
            return Ok(None);
        };
        let rows = inbox_items::Entity::find()
            .filter(inbox_items::Column::TeamId.eq(t.team.id))
            .filter(inbox_items::Column::ContactId.eq(id))
            .order_by_desc(inbox_items::Column::ReceivedAt)
            .order_by_desc(inbox_items::Column::Id)
            .limit(RECENT)
            .all(&app.db)
            .await?;
        let recent = items_json(&app.db, rows, app.meta.human_agent).await?;
        Ok::<_, DbErr>(Some(ContactDetail { contact, recent }))
    };
    match found.await {
        Ok(Some(c)) => Json(c).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "contact read"),
    }
}

/// The tags of a change, checked: trimmed, lowercased, each once, at most 20.
fn checked_tags(raw: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in raw {
        let t = inbox::tag(t)?;
        if !out.contains(&t) {
            out.push(t);
        }
    }
    (out.len() <= MAX_TAGS).then_some(out)
}

/// Sets a contact's notes, replaces its tags, opts it out of broadcasts, or any of them. Every
/// member, but only owners and admins opt a contact back in (`opted_out: false`, else `403
/// forbidden`). `422 invalid_contact` names the bad `field` (`notes` or `tags`).
#[utoipa::path(patch, path = "/contacts/{id}", tag = "contacts", request_body = ContactChange,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Contact), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn change(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ContactId(id): ContactId,
    Body(input): Body<ContactChange>,
) -> Response {
    // Opting someone back in widens who a broadcast reaches.
    if input.opted_out == Some(false) && !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let notes = input.notes.map(|n| n.filter(|n| !n.trim().is_empty()));
    if matches!(&notes, Some(Some(n)) if n.chars().count() > MAX_NOTES) {
        return invalid("notes");
    }
    let tags = match input.tags.as_deref().map(checked_tags) {
        Some(None) => return invalid("tags"),
        Some(Some(tags)) => Some(tags),
        None => None,
    };
    let saved = async {
        let txn = app.db.begin().await?;
        // The row lock `inbox::add_tag` takes too, so the set stays within its cap.
        let lock = "SELECT 1 FROM contacts WHERE id = $1 AND team_id = $2 FOR UPDATE";
        let key: Vec<Value> = vec![id.into(), t.team.id.into()];
        if txn.query_one_raw(stmt(lock.into(), key)).await?.is_none() {
            return Ok(None);
        }
        if let Some(notes) = notes {
            let sql = "UPDATE contacts SET notes = $2 WHERE id = $1";
            txn.execute_raw(stmt(sql.into(), vec![id.into(), notes.into()]))
                .await?;
        }
        if let Some(out) = input.opted_out {
            let sql = if out {
                "INSERT INTO contact_opt_outs (team_id, platform, external_id) \
                 SELECT team_id, platform, external_id FROM contacts WHERE id = $1 \
                 ON CONFLICT DO NOTHING"
            } else {
                "DELETE FROM contact_opt_outs o USING contacts c WHERE c.id = $1 \
                 AND o.team_id = c.team_id AND o.platform = c.platform \
                 AND o.external_id = c.external_id"
            };
            txn.execute_raw(stmt(sql.into(), vec![id.into()])).await?;
        }
        if let Some(tags) = tags {
            let sql = "DELETE FROM contact_tags WHERE contact_id = $1";
            txn.execute_raw(stmt(sql.into(), vec![id.into()])).await?;
            for tag in tags {
                let sql = "INSERT INTO contact_tags (contact_id, tag) VALUES ($1, $2)";
                txn.execute_raw(stmt(sql.into(), vec![id.into(), tag.into()]))
                    .await?;
            }
        }
        txn.commit().await?;
        find(&app.db, t.team.id, id).await
    };
    match saved.await {
        Ok(Some(c)) => Json(c).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "contact change"),
    }
}

/// Deletes a contact with its notes and tags. Owners and admins. An opt-out of broadcasts is
/// kept (the platform and the person's id on it), so a later contact of theirs is opted out. Its inbox items stay, without
/// a contact; a later item of the same person makes a new one.
#[utoipa::path(delete, path = "/contacts/{id}", tag = "contacts", params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ContactId(id): ContactId,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let sql = "DELETE FROM contacts WHERE id = $1 AND team_id = $2";
    let key: Vec<Value> = vec![id.into(), t.team.id.into()];
    match app.db.execute_raw(stmt(sql.into(), key)).await {
        Ok(r) if r.rows_affected() == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => not_found(),
        Err(e) => internal(e, "contact delete"),
    }
}

/// The tags the team's contacts have, the most used first, then by name.
#[utoipa::path(get, path = "/contact-tags", tag = "contacts",
    responses((status = 200, body = [TagCount]), (status = 401, body = Error)))]
async fn tags(State(app): State<AppState>, t: InTeam) -> Response {
    let sql = "SELECT t.tag, count(*) AS count FROM contact_tags t \
               JOIN contacts c ON c.id = t.contact_id WHERE c.team_id = $1 \
               GROUP BY t.tag ORDER BY count DESC, t.tag";
    let found = async {
        let rows = app
            .db
            .query_all_raw(stmt(sql.into(), vec![t.team.id.into()]))
            .await?;
        rows.iter()
            .map(|r| {
                Ok(TagCount {
                    tag: r.try_get("", "tag")?,
                    count: r.try_get("", "count")?,
                })
            })
            .collect::<Result<Vec<_>, DbErr>>()
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "contact tags"),
    }
}

/// One row of a contacts CSV: a person without a network, so its handle is the identity.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportRow {
    /// Required. Trimmed, without a leading `@`, 1 to 100 characters and no spaces: it is
    /// matched to an existing contact's handle in any case. A row without one is `invalid`.
    #[serde(default)]
    pub handle: String,
    /// Absent or blank: the contact keeps the name it has, and a new one has none.
    pub display_name: Option<String>,
    /// Kept on the contact; no inbox item sets it.
    pub email: Option<String>,
    /// Created if the team has them not: each 1 to 30 characters after trimming and
    /// lowercasing, no commas, at most 20 with the ones the contact already has.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactImport {
    /// 1 to 2000 rows, in the file's order.
    pub rows: Vec<ImportRow>,
}

#[derive(Serialize, ToSchema)]
pub struct InvalidRow {
    /// Its place in `rows`: 1 for the first row under the header.
    pub row: usize,
    /// `handle_required`, `invalid_handle`, `invalid_tag` or `too_many_tags`. Nothing was
    /// written for this row.
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub struct ImportSummary {
    /// Contacts made new.
    pub created: usize,
    /// Rows that matched a contact with their handle: its name took the row's, or kept its own
    /// when the row had none, and its tags gained the row's.
    pub updated: usize,
    /// Rows whose handle another row of the file had already named.
    pub skipped: usize,
    /// Rows left out, with their numbers and why.
    pub invalid: Vec<InvalidRow>,
}

/// `handle` trimmed and without its leading `@`, for matching; `None` when it cannot be one.
fn import_handle(raw: &str) -> Option<String> {
    let handle = raw.trim().strip_prefix('@').unwrap_or(raw.trim()).trim();
    let ok = (1..=MAX_HANDLE_CHARS).contains(&handle.chars().count())
        && !handle.chars().any(|c| c.is_control() || c.is_whitespace());
    ok.then(|| handle.to_owned())
}

/// A row's tags, checked with `inbox::tag` and each once. `Err` is the row's reason.
fn import_tags(raw: &[String]) -> Result<Vec<String>, &'static str> {
    let mut tags: Vec<String> = Vec::new();
    for raw in raw {
        let tag = inbox::tag(raw).ok_or("invalid_tag")?;
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    if tags.len() > MAX_TAGS {
        return Err("too_many_tags");
    }
    Ok(tags)
}

/// Every contact of `team` with `handle` as a lowercased, `@`-stripped comparison, and the tags
/// each already has.
const MATCHES: &str = "SELECT c.id, COALESCE(array_agg(t.tag) FILTER (WHERE t.tag IS NOT NULL), \
    '{}') AS tags FROM contacts c LEFT JOIN contact_tags t ON t.contact_id = c.id \
    WHERE c.team_id = $1 AND c.handle IS NOT NULL \
    AND lower(btrim(c.handle, '@')) = $2 GROUP BY c.id ORDER BY c.id";

async fn add_tags(txn: &impl ConnectionTrait, contact: Uuid, tags: &[String]) -> Result<(), DbErr> {
    for tag in tags {
        let sql = "INSERT INTO contact_tags (contact_id, tag) SELECT c.id, $2 FROM contacts c \
                   WHERE c.id = $1 AND (SELECT count(*) FROM contact_tags \
                   WHERE contact_id = $1) < $3 ON CONFLICT DO NOTHING";
        let values = vec![contact.into(), tag.clone().into(), (MAX_TAGS as i64).into()];
        txn.execute_raw(stmt(sql.into(), values)).await?;
    }
    Ok(())
}

/// Imports a team's spreadsheet: one contact per row, matched on handle in any case, the
/// contact's name and tags taking the row's. All or nothing.
async fn import_rows(
    app: &AppState,
    team: Uuid,
    rows: Vec<ImportRow>,
) -> Result<Result<ImportSummary, Response>, DbErr> {
    let limits = billing::limits_of(app.billing_enabled, &app.db, team).await?;
    let txn = app.db.begin().await?;
    // One import at a time per team, so a plan's contact cap cannot be passed by two at once.
    let lock = stmt(
        "SELECT 1 FROM teams WHERE id = $1 FOR UPDATE".into(),
        vec![team.into()],
    );
    txn.query_one_raw(lock).await?;
    let mut contacts = if limits.contacts.is_some() {
        let count = stmt(
            "SELECT count(*) AS n FROM contacts WHERE team_id = $1".into(),
            vec![team.into()],
        );
        match txn.query_one_raw(count).await? {
            Some(row) => row.try_get::<i64>("", "n")?,
            None => 0,
        }
    } else {
        0
    };
    let mut summary = ImportSummary {
        created: 0,
        updated: 0,
        skipped: 0,
        invalid: Vec::new(),
    };
    let mut seen: HashSet<String> = HashSet::new();
    for (n, row) in rows.into_iter().enumerate() {
        let number = n + 1;
        if row.handle.trim().is_empty() {
            summary.invalid.push(InvalidRow {
                row: number,
                reason: "handle_required".to_owned(),
            });
            continue;
        }
        let Some(handle) = import_handle(&row.handle) else {
            summary.invalid.push(InvalidRow {
                row: number,
                reason: "invalid_handle".to_owned(),
            });
            continue;
        };
        let tags = match import_tags(&row.tags) {
            Ok(tags) => tags,
            Err(reason) => {
                summary.invalid.push(InvalidRow {
                    row: number,
                    reason: reason.to_owned(),
                });
                continue;
            }
        };
        let key = handle.to_lowercase();
        if !seen.insert(key.clone()) {
            summary.skipped += 1;
            continue;
        }
        let name = row
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        let email = row
            .email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_owned);
        let matches = txn
            .query_all_raw(stmt(MATCHES.into(), vec![team.into(), key.clone().into()]))
            .await?;
        if matches.is_empty() {
            if limits.contacts.is_some_and(|max| contacts >= max) {
                return Ok(Err(plan_limit(Limit::Contacts)));
            }
            // A row's contact has no network: `platform` says where it came from.
            let sql = "INSERT INTO contacts AS k (id, team_id, platform, external_id, handle, \
                       display_name, email, first_seen_at, last_seen_at) \
                       VALUES ($1, $2, 'import', $3, $4, $5, $6, now(), now()) \
                       ON CONFLICT (team_id, platform, external_id) DO UPDATE SET \
                       display_name = COALESCE(EXCLUDED.display_name, k.display_name), \
                       email = COALESCE(EXCLUDED.email, k.email) \
                       RETURNING k.id, (xmax = 0) AS inserted";
            let values = vec![
                Uuid::now_v7().into(),
                team.into(),
                key.into(),
                handle.into(),
                name.into(),
                email.into(),
            ];
            let made = txn
                .query_one_raw(stmt(sql.into(), values))
                .await?
                .ok_or_else(|| DbErr::RecordNotFound("contact import insert".into()))?;
            if made.try_get::<bool>("", "inserted")? {
                summary.created += 1;
                contacts += 1;
            } else {
                summary.updated += 1;
            }
            add_tags(&txn, made.try_get("", "id")?, &tags).await?;
        } else {
            let mut got: Vec<(Uuid, Vec<String>)> = Vec::new();
            for found in &matches {
                let existing: Vec<String> = found.try_get("", "tags")?;
                let union = existing
                    .iter()
                    .chain(tags.iter())
                    .cloned()
                    .collect::<HashSet<String>>();
                if union.len() > MAX_TAGS {
                    break;
                }
                got.push((found.try_get("", "id")?, existing));
            }
            if got.len() != matches.len() {
                summary.invalid.push(InvalidRow {
                    row: number,
                    reason: "too_many_tags".to_owned(),
                });
                continue;
            }
            for (id, existing) in got {
                let sql = "UPDATE contacts SET display_name = COALESCE($2, display_name), \
                           email = COALESCE($3, email) WHERE id = $1";
                let values = vec![id.into(), name.clone().into(), email.clone().into()];
                txn.execute_raw(stmt(sql.into(), values)).await?;
                let missing: Vec<String> = tags
                    .iter()
                    .filter(|t| !existing.contains(t))
                    .cloned()
                    .collect();
                add_tags(&txn, id, &missing).await?;
            }
            summary.updated += 1;
        }
    }
    txn.commit().await?;
    Ok(Ok(summary))
}

/// Imports up to 2000 contacts from a CSV export, for a team moving in from a spreadsheet. A
/// handle is required; a row whose handle an existing contact has, in any case, updates that
/// contact's name and adds its tags instead of making a second one. A handle the file repeats is
/// skipped, and a row with no handle, a tag that cannot be one, or tags over the contact's 20 is
/// `invalid` with its number, without writing anything. Any member. `429 rate_limited` like
/// other bulk writes, `422 too_many_rows` over 2000, and `402 plan_limit` (with `limit:
/// "contacts"`) when billing is on and the new contacts would pass the plan's cap.
#[utoipa::path(post, path = "/contacts/import", tag = "contacts", request_body = ContactImport,
    responses((status = 200, body = ImportSummary), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error),
        (status = 422, body = Error), (status = 429, body = Error)))]
async fn import(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<ContactImport>,
) -> Response {
    if body.rows.len() > MAX_IMPORT {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "too_many_rows");
    }
    if !app.post_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match import_rows(&app, t.team.id, body.rows).await {
        Ok(Ok(summary)) => Json(summary).into_response(),
        Ok(Err(response)) => response,
        Err(e) => internal(e, "contact import"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list))
        .routes(routes!(import))
        .routes(routes!(show, change, destroy))
        .routes(routes!(tags))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get("/v1/contacts", v1(super::MAX_CONTACTS_BODY_BYTES), list),
        Route::get(
            "/v1/contacts/{id}",
            v1(super::MAX_CONTACTS_BODY_BYTES),
            show,
        ),
        Route::get("/v1/contact-tags", v1(super::MAX_CONTACTS_BODY_BYTES), tags),
        Route::patch(
            "/v1/contacts/{id}",
            v1(super::MAX_CONTACTS_BODY_BYTES),
            change,
        ),
        Route::delete(
            "/v1/contacts/{id}",
            v1(super::MAX_CONTACTS_BODY_BYTES),
            destroy,
        ),
        Route::post(
            "/v1/contacts/import",
            v1(super::MAX_CONTACTS_BODY_BYTES),
            import,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_pages_filter_then_page() {
        let n = Narrow {
            q: Some("50%_off"),
            tag: Some("vip"),
            platform: Some("bluesky"),
            accounts: None,
            cursor: seen_of(
                &URL_SAFE_NO_PAD.encode(format!("2026-01-02T03:04:05.000006Z|{}", Uuid::nil())),
            ),
        };
        assert!(n.cursor.is_some());
        assert_eq!(seen_of("x"), None);
        let got = contacts_sql(Uuid::nil(), &n, 50);
        assert!(got.sql.ends_with(
            " WHERE c.team_id = $1 AND (c.handle ILIKE $2 OR c.display_name ILIKE $2) \
             AND EXISTS (SELECT 1 FROM contact_tags t WHERE t.contact_id = c.id AND t.tag = $3) \
             AND c.platform = $4 AND (c.last_seen_at, c.id) < ($5, $6) \
             ORDER BY c.last_seen_at DESC, c.id DESC LIMIT $7"
        ));
        let values = got.values.unwrap().0;
        assert_eq!(values[1], Value::from("%50\\%\\_off%".to_owned()));
        assert_eq!(values[6], Value::from(51i64));
    }

    #[test]
    fn contacts_narrow_to_the_accounts_they_wrote_to() {
        let ids = [Uuid::nil(), Uuid::max()];
        let n = Narrow {
            accounts: Some(&ids),
            ..Narrow::default()
        };
        let got = contacts_sql(Uuid::nil(), &n, 50);
        assert!(got.sql.ends_with(
            " WHERE c.team_id = $1 AND EXISTS (SELECT 1 FROM inbox_items i WHERE i.contact_id = c.id \
             AND i.social_account_id = ANY($2)) ORDER BY c.last_seen_at DESC, c.id DESC LIMIT $3"
        ));
    }

    #[test]
    fn tag_sets_are_checked() {
        let raw = |t: &[&str]| t.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            checked_tags(&raw(&[" VIP ", "vip", "lead"])),
            Some(raw(&["vip", "lead"]))
        );
        assert_eq!(checked_tags(&raw(&["a,b"])), None);
        let many: Vec<String> = (0..21).map(|n| format!("t{n}")).collect();
        assert_eq!(checked_tags(&many), None);
        assert_eq!(checked_tags(&many[..20]).map(|t| t.len()), Some(20));
    }
}
