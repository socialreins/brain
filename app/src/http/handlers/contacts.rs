//! Contacts of the current team: the people who wrote to its accounts, one per platform and
//! author id, made and kept up by the inbox (`inbox::store`). A team can also import a
//! spreadsheet (`POST /contacts/import`): a row has no network, so it is one contact of the
//! platform `import`, matched to an existing contact by handle in any case. Every member reads
//! them and writes their notes and tags, as with inbox items; owners and admins delete one.
//! `opted_out` keeps a contact out of broadcasts (`crate::services::broadcasts`). Like the inbox,
//! these routes take a session only.
use crate::http::extract::State;
use crate::services::team_turn::team_turn;
use std::collections::{HashMap, HashSet};

use crate::database::{
    ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, TransactionTrait, Value,
};
use axum::{
    extract::{rejection::QueryRejection, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset, SecondsFormat};
use uuid::Uuid;

use crate::services::numbered::{ContactId, ID_PARAM};

use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::inbox::{items_json, tags_of};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::contacts::{
    import_handle, import_tags, ContactChange, ContactImport, ContactQuery, ImportRow,
};
use crate::http::resources::contacts::{
    Contact, ContactDetail, ContactPage, ImportSummary, InvalidRow, TagCount,
};
use crate::http::resources::waitlist::Error;
use crate::modules::billing::handlers::plan_limit;
use crate::modules::billing::{self, Limit};
use crate::services::inbox::{self, MAX_TAGS};
use crate::{
    models::{db_err, InboxItem},
    state::AppState,
};

const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;
/// Items in a contact's `recent`.
const RECENT: u64 = 20;
/// Rows one import takes.
const MAX_IMPORT: usize = 2000;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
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
pub async fn list(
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
pub async fn show(State(app): State<AppState>, t: InTeam, ContactId(id): ContactId) -> Response {
    let found = async {
        let Some(contact) = find(&app.db, t.team.id, id).await? else {
            return Ok(None);
        };
        let rows = InboxItem::query()
            .filter(InboxItem::team_id.eq(t.team.id))
            .filter(InboxItem::contact_id.eq(id))
            .order_by(InboxItem::received_at.desc())
            .order_by(InboxItem::id.desc())
            .limit(RECENT)
            .get()
            .await
            .map_err(db_err)?;
        let recent = items_json(&app.db, rows, app.connectors.meta.human_agent()).await?;
        Ok::<_, DbErr>(Some(ContactDetail { contact, recent }))
    };
    match found.await {
        Ok(Some(c)) => Json(c).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "contact read"),
    }
}

/// Sets a contact's notes, replaces its tags, opts it out of broadcasts, or any of them. Every
/// member, but only owners and admins opt a contact back in (`opted_out: false`, else `403
/// forbidden`). `422 invalid_contact` names the bad `field` (`notes` or `tags`).
#[utoipa::path(patch, path = "/contacts/{id}", tag = "contacts", request_body = ContactChange,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Contact), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn change(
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
    let (notes, tags) = match input.validated() {
        Ok(clean) => clean,
        Err(invalid) => return invalid.into_response(),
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
pub async fn destroy(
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
pub async fn tags(State(app): State<AppState>, t: InTeam) -> Response {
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

/// Locks the contacts of team `$1` that a row of an import may be: the handle, lowercased and
/// without its outer `@`s, is one of `$2`, or an import made the contact for that very handle.
/// The lock keeps their tags as read until the import commits (`inbox::add_tag` takes it too).
const LOCK_KNOWN: &str = "SELECT c.id, CASE WHEN c.platform = 'import' THEN c.external_id END \
    AS made_for, lower(btrim(c.handle, '@')) AS matched FROM contacts c WHERE c.id IN (\
    SELECT m.id FROM contacts m JOIN jsonb_array_elements_text($2) k(v) \
    ON lower(btrim(m.handle, '@')) = k.v WHERE m.team_id = $1 \
    UNION SELECT m.id FROM contacts m JOIN jsonb_array_elements_text($2) k(v) \
    ON m.external_id = k.v WHERE m.team_id = $1 AND m.platform = 'import') \
    ORDER BY c.id FOR NO KEY UPDATE OF c";

/// A contact during an import: one the team had, or one an earlier row made.
struct Imported {
    id: Uuid,
    /// The external id and handle it is inserted with; `None` for a contact the team had.
    new: Option<(String, String)>,
    /// What the rows set; `None` leaves what is stored.
    name: Option<String>,
    email: Option<String>,
    tags: HashSet<String>,
    added: Vec<String>,
}

impl Imported {
    fn set(&mut self, name: &Option<String>, email: &Option<String>) {
        self.name = name.clone().or(self.name.take());
        self.email = email.clone().or(self.email.take());
    }

    /// Adds the tags it has not, in order, while there is room.
    fn tag(&mut self, tags: &[String]) {
        for tag in tags {
            if self.tags.len() < MAX_TAGS && self.tags.insert(tag.clone()) {
                self.added.push(tag.clone());
            }
        }
    }
}

/// The contacts an import works on, read once and written once: a row costs no query, so the
/// team's lock is held for a moment however many contacts it has.
#[derive(Default)]
struct Book {
    contacts: Vec<Imported>,
    /// Places in `contacts` by the handle as rows are matched to it.
    by_handle: HashMap<String, Vec<usize>>,
    /// Places in `contacts` of those an import made, by external id.
    by_external: HashMap<String, usize>,
    /// Each handle of the file as Postgres lowercases and strips it.
    matched: HashMap<String, String>,
}

impl Book {
    async fn read(
        txn: &impl ConnectionTrait,
        team: Uuid,
        handles: &[String],
    ) -> Result<Self, DbErr> {
        let mut book = Self::default();
        let keys: Vec<String> = handles.iter().map(|h| h.to_lowercase()).collect();
        let sql =
            "SELECT v, lower(btrim(v, '@')) AS matched FROM jsonb_array_elements_text($1) h(v)";
        let values = vec![serde_json::json!(handles).into()];
        for r in txn.query_all_raw(stmt(sql.into(), values)).await? {
            let matched = r.try_get("", "matched")?;
            book.matched.insert(r.try_get("", "v")?, matched);
        }
        let values = vec![team.into(), serde_json::json!(keys).into()];
        let mut places = HashMap::new();
        for r in txn.query_all_raw(stmt(LOCK_KNOWN.into(), values)).await? {
            let id: Uuid = r.try_get("", "id")?;
            let place = book.contacts.len();
            places.insert(id, place);
            if let Some(matched) = r.try_get::<Option<String>>("", "matched")? {
                book.by_handle.entry(matched).or_default().push(place);
            }
            if let Some(external) = r.try_get::<Option<String>>("", "made_for")? {
                book.by_external.insert(external, place);
            }
            book.contacts.push(Imported {
                id,
                new: None,
                name: None,
                email: None,
                tags: HashSet::new(),
                added: Vec::new(),
            });
        }
        // Read after the lock, so none is added in between.
        let sql = "SELECT t.contact_id, t.tag FROM jsonb_array_elements_text($1) k(v) \
                   JOIN contact_tags t ON t.contact_id = k.v::uuid";
        let ids: Vec<Uuid> = book.contacts.iter().map(|c| c.id).collect();
        let values = vec![serde_json::json!(ids).into()];
        for r in txn.query_all_raw(stmt(sql.into(), values)).await? {
            let id: Uuid = r.try_get("", "contact_id")?;
            if let Some(&place) = places.get(&id) {
                book.contacts[place].tags.insert(r.try_get("", "tag")?);
            }
        }
        Ok(book)
    }

    /// Adds the contact a row makes.
    fn make(&mut self, external: String, handle: String) -> &mut Imported {
        let place = self.contacts.len();
        if let Some(matched) = self.matched.get(&handle) {
            self.by_handle
                .entry(matched.clone())
                .or_default()
                .push(place);
        }
        self.by_external.insert(external.clone(), place);
        self.contacts.push(Imported {
            id: Uuid::now_v7(),
            new: Some((external, handle)),
            name: None,
            email: None,
            tags: HashSet::new(),
            added: Vec::new(),
        });
        &mut self.contacts[place]
    }

    async fn write(&self, txn: &impl ConnectionTrait, team: Uuid) -> Result<(), DbErr> {
        let (mut made, mut changed, mut tags) = (Vec::new(), Vec::new(), Vec::new());
        for c in &self.contacts {
            if let Some((external, handle)) = &c.new {
                made.push(serde_json::json!({"id": c.id, "external_id": external,
                    "handle": handle, "name": c.name, "email": c.email}));
            } else if c.name.is_some() || c.email.is_some() {
                changed.push(serde_json::json!({"id": c.id, "name": c.name, "email": c.email}));
            }
            tags.extend(
                c.added
                    .iter()
                    .map(|t| serde_json::json!({"id": c.id, "tag": t})),
            );
        }
        // Inserted in the file's order, which their numbers follow. A row's contact has no
        // network: `platform` says where it came from.
        let make = "INSERT INTO contacts (id, team_id, platform, external_id, handle, \
                    display_name, email, first_seen_at, last_seen_at) \
                    SELECT (r.v->>'id')::uuid, $2::uuid, 'import', r.v->>'external_id', \
                    r.v->>'handle', r.v->>'name', r.v->>'email', now(), now() \
                    FROM jsonb_array_elements($1) WITH ORDINALITY r(v, n) ORDER BY r.n";
        let change = "UPDATE contacts c SET \
                      display_name = COALESCE(r.v->>'name', c.display_name), \
                      email = COALESCE(r.v->>'email', c.email) \
                      FROM jsonb_array_elements($1) r(v) \
                      WHERE c.id = (r.v->>'id')::uuid AND c.team_id = $2";
        let tag = "INSERT INTO contact_tags (contact_id, tag) \
                   SELECT (r.v->>'id')::uuid, r.v->>'tag' FROM jsonb_array_elements($1) r(v) \
                   ON CONFLICT DO NOTHING";
        for (sql, rows, of_team) in [
            (make, made, true),
            (change, changed, true),
            (tag, tags, false),
        ] {
            if !rows.is_empty() {
                let mut values: Vec<Value> = vec![serde_json::Value::Array(rows).into()];
                values.extend(of_team.then(|| Value::from(team)));
                txn.execute_raw(stmt(sql.into(), values)).await?;
            }
        }
        Ok(())
    }
}

/// Imports a team's spreadsheet: one contact per row, matched on handle in any case, the
/// contact's name and tags taking the row's. All or nothing.
async fn import_rows(
    app: &AppState,
    team: Uuid,
    rows: Vec<ImportRow>,
) -> Result<Result<ImportSummary, Response>, DbErr> {
    let limits = billing::limits_of(app.billing.on(), &app.db, team).await?;
    let _turn = team_turn(team).await?;
    let txn = app.db.begin().await?;
    // One import at a time per team, so a plan's contact cap cannot be passed by two at once.
    // `NO KEY`: rows that point at the team (a post, an upload) are written meanwhile.
    let lock = stmt(
        "SELECT 1 FROM teams WHERE id = $1 FOR NO KEY UPDATE".into(),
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
    let handles: Vec<String> = rows
        .iter()
        .filter_map(|r| import_handle(&r.handle))
        .collect();
    let mut book = Book::read(&txn, team, &handles).await?;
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
        let matches = book.by_handle.get(&key).cloned().unwrap_or_default();
        if matches.is_empty() {
            if limits.contacts.is_some_and(|max| contacts >= max) {
                return Ok(Err(plan_limit(Limit::Contacts)));
            }
            let contact = match book.by_external.get(&key) {
                // An import made it, for a handle that is not matched as it is written (`@@ada`).
                Some(&place) => {
                    summary.updated += 1;
                    &mut book.contacts[place]
                }
                None => {
                    summary.created += 1;
                    contacts += 1;
                    book.make(key, handle)
                }
            };
            contact.set(&name, &email);
            contact.tag(&tags);
        } else {
            let fits = |c: &Imported| {
                c.tags.len() + tags.iter().filter(|t| !c.tags.contains(*t)).count() <= MAX_TAGS
            };
            if !matches.iter().all(|&place| fits(&book.contacts[place])) {
                summary.invalid.push(InvalidRow {
                    row: number,
                    reason: "too_many_tags".to_owned(),
                });
                continue;
            }
            for place in matches {
                book.contacts[place].set(&name, &email);
                book.contacts[place].tag(&tags);
            }
            summary.updated += 1;
        }
    }
    book.write(&txn, team).await?;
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
pub async fn import(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<ContactImport>,
) -> Response {
    if body.rows.len() > MAX_IMPORT {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "too_many_rows");
    }
    if !app.limiters.post.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match import_rows(&app, t.team.id, body.rows).await {
        Ok(Ok(summary)) => Json(summary).into_response(),
        Ok(Err(response)) => response,
        Err(e) => internal(e, "contact import"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(list, show, change, destroy, tags, import))]
pub struct Doc;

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
        let values = got.values;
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
}
