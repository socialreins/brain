//! The site admin console, `/v1/admin/*`: totals, users, teams, waitlist approval, the sign-up
//! rules, the social apps (the credentials of the apps registered at each network) and the admins
//! themselves. Only for a site admin (`admins.rs`), signed in with the session cookie (API tokens
//! do not reach it: `CurrentUser` reads the cookie alone). Nothing here returns post bodies,
//! tokens or any credential: a social app's secret goes in and is never given back. The waitlist list itself is `waitlist::admin_list`.
use std::collections::BTreeMap;

use axum::{
    extract::{rejection::QueryRejection, FromRequestParts, Path, Query, State},
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset, Utc};
use sea_orm::{
    sea_query::Expr, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QueryResult, QuerySelect, Statement,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    auth::{internal, signup_rules, Body, CurrentUser, FromWeb},
    waitlist::{error, is_admin, like, AdminSignup, Error, Reply},
};
use crate::{
    admins::{RemoveError, Source},
    config::signup_entry,
    models::waitlist_signups,
    provider_apps::{Input, SaveError, Status},
    rate_limit::{daily_refund, daily_reserve},
    settings::{self, SaveError as SettingsError},
    state::AppState,
};

const DEFAULT_LIMIT: u64 = 50;
const MAX_LIMIT: u64 = 200;
const MAX_QUERY_CHARS: usize = 200;
const MAX_SIGNUP_DOMAINS: usize = 50;
const INVITE_SUBJECT: &str = "You can now create your SocialReins account";
const INVITE_BUCKET: &str = "waitlist:invite";
/// Invite emails per rolling 24 hours, so a batch cannot use up the mail provider's allowance
/// for sign-in links. `approve` (one by hand) is not counted.
const INVITES_PER_DAY: i64 = 100;
/// Most signups one batch invites.
const MAX_INVITE_BATCH: usize = 50;

/// A user in `ADMIN_EMAILS` (or `OWNER_EMAIL`) with a session cookie: `401 unauthorized` signed out, `403 forbidden`
/// for anyone else.
pub struct Admin(pub CurrentUser);

impl FromRequestParts<AppState> for Admin {
    type Rejection = Reply;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, Reply> {
        let current = CurrentUser::from_request_parts(parts, app).await?;
        if !is_admin(app, &current.0.email).await {
            return Err(error(StatusCode::FORBIDDEN, "forbidden"));
        }
        Ok(Self(current))
    }
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: impl IntoIterator<Item = sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

#[derive(Serialize, ToSchema)]
pub struct AccountTotals {
    pub total: i64,
    /// Connected accounts per provider, e.g. `{"bluesky": 3}`; a provider with none is absent.
    pub by_provider: BTreeMap<String, i64>,
}

#[derive(Serialize, ToSchema)]
pub struct WaitlistTotals {
    pub total: i64,
    pub verified: i64,
    /// Invited: an admin approved the email for sign-up (`approved_at`).
    pub approved: i64,
    /// Approved emails that have an account.
    pub signed_up: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Overview {
    pub users: i64,
    /// Accounts created in the last 7 days.
    pub new_users_7d: i64,
    pub teams: i64,
    pub accounts: AccountTotals,
    /// Posts per status. `scheduled`, `published` and `failed` are always there; `draft`,
    /// `queued` and `deleted` only when a post has that status.
    pub posts: BTreeMap<String, i64>,
    pub waitlist: WaitlistTotals,
}

const OVERVIEW: &str = "SELECT (SELECT count(*) FROM users) AS users, \
    (SELECT count(*) FROM users WHERE created_at > now() - interval '7 days') AS new_users_7d, \
    (SELECT count(*) FROM teams) AS teams, \
    (SELECT count(*) FROM waitlist_signups) AS waitlist, \
    (SELECT count(*) FROM waitlist_signups WHERE verified_at IS NOT NULL) AS verified, \
    (SELECT count(*) FROM waitlist_signups WHERE approved_at IS NOT NULL) AS approved, \
    (SELECT count(*) FROM waitlist_signups w WHERE w.approved_at IS NOT NULL \
      AND EXISTS (SELECT 1 FROM users u WHERE u.email = w.email)) AS signed_up, \
    COALESCE((SELECT jsonb_object_agg(provider, n) FROM \
      (SELECT provider, count(*) AS n FROM social_accounts GROUP BY provider) a), '{}') AS accounts, \
    COALESCE((SELECT jsonb_object_agg(status, n) FROM \
      (SELECT status, count(*) AS n FROM posts GROUP BY status) p), '{}') AS posts";

/// A `{name: count}` JSON column.
fn counts(row: &QueryResult, col: &str) -> Result<BTreeMap<String, i64>, DbErr> {
    let value: serde_json::Value = row.try_get("", col)?;
    serde_json::from_value(value).map_err(|e| DbErr::Custom(format!("{col}: {e}")))
}

/// Totals for the console's first page. Counts only.
#[utoipa::path(get, path = "/admin/overview", tag = "admin", security(("session" = [])),
    responses((status = 200, body = Overview), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
async fn overview(State(app): State<AppState>, _: Admin) -> Response {
    let found = async {
        let row = app
            .db
            .query_one_raw(stmt(OVERVIEW, []))
            .await?
            .ok_or_else(|| DbErr::RecordNotFound("overview".into()))?;
        let by_provider = counts(&row, "accounts")?;
        let mut posts = counts(&row, "posts")?;
        for status in ["scheduled", "published", "failed"] {
            posts.entry(status.into()).or_insert(0);
        }
        Ok::<_, DbErr>(Overview {
            users: row.try_get("", "users")?,
            new_users_7d: row.try_get("", "new_users_7d")?,
            teams: row.try_get("", "teams")?,
            accounts: AccountTotals {
                total: by_provider.values().sum(),
                by_provider,
            },
            posts,
            waitlist: WaitlistTotals {
                total: row.try_get("", "waitlist")?,
                verified: row.try_get("", "verified")?,
                approved: row.try_get("", "approved")?,
                signed_up: row.try_get("", "signed_up")?,
            },
        })
    };
    match found.await {
        Ok(overview) => Json(overview).into_response(),
        Err(e) => internal(e, "admin overview"),
    }
}

#[derive(Deserialize, IntoParams)]
pub struct ListQuery {
    /// Case-insensitive substring to match, at most 200 characters.
    pub q: Option<String>,
    /// Rows per page, 1 to 200. 50 when absent.
    pub limit: Option<u64>,
    /// Rows to skip. 0 when absent.
    pub offset: Option<u64>,
}

/// The `LIKE` pattern, limit and offset of `q`; `None` is a `422 invalid_query`.
fn page(q: Result<Query<ListQuery>, QueryRejection>) -> Option<(String, i64, i64)> {
    let Query(q) = q.ok()?;
    let text = q.q.as_deref().unwrap_or_default().trim();
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if text.chars().count() > MAX_QUERY_CHARS || !(1..=MAX_LIMIT).contains(&limit) {
        return None;
    }
    let offset = i64::try_from(q.offset.unwrap_or(0)).ok()?;
    Some((like(text), limit.cast_signed(), offset))
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct UserTeam {
    pub id: Uuid,
    pub name: String,
    /// `owner`, `admin` or `member`.
    pub role: String,
}

#[derive(Serialize, ToSchema)]
pub struct AdminUser {
    pub id: Uuid,
    pub email: String,
    pub name: String,
    /// In `ADMIN_EMAILS`.
    pub is_admin: bool,
    pub created_at: DateTime<FixedOffset>,
    /// When the newest session still stored began; `null` once signed out everywhere or
    /// expired. Sign-ins are not tracked beyond that.
    pub last_sign_in_at: Option<DateTime<FixedOffset>>,
    /// Oldest membership first.
    pub teams: Vec<UserTeam>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminUsers {
    /// Users matching `q`, whatever the page.
    pub total: i64,
    /// Newest first.
    pub users: Vec<AdminUser>,
}

// `u.email`, `u.name` and `t.name` are matched by trigram (`m20270117_000001_search_trigram`).
const USERS: &str = "SELECT u.id, u.email, u.name, u.created_at, \
    (SELECT max(s.created_at) FROM sessions s WHERE s.user_id = u.id) AS last_sign_in_at, \
    COALESCE((SELECT jsonb_agg(jsonb_build_object('id', t.id, 'name', t.name, 'role', m.role) \
        ORDER BY m.created_at, t.id) \
      FROM team_user m JOIN teams t ON t.id = m.team_id WHERE m.user_id = u.id), '[]') AS teams \
    FROM users u WHERE u.email ILIKE $1 OR u.name ILIKE $1 \
    ORDER BY u.created_at DESC, u.id DESC LIMIT $2 OFFSET $3";

async fn total(app: &AppState, sql: &str, pattern: &str) -> Result<i64, DbErr> {
    let row = app.db.query_one_raw(stmt(sql, [pattern.into()])).await?;
    row.map_or(Ok(0), |r| r.try_get("", "n"))
}

/// Every account with its teams. `q` matches the email or the name.
#[utoipa::path(get, path = "/admin/users", tag = "admin", security(("session" = [])),
    params(ListQuery),
    responses((status = 200, body = AdminUsers), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn users(
    State(app): State<AppState>,
    _: Admin,
    q: Result<Query<ListQuery>, QueryRejection>,
) -> Response {
    let Some((pattern, limit, offset)) = page(q) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        let count = "SELECT count(*) AS n FROM users u WHERE u.email ILIKE $1 OR u.name ILIKE $1";
        let total = total(&app, count, &pattern).await?;
        let values = [pattern.into(), limit.into(), offset.into()];
        let rows = app.db.query_all_raw(stmt(USERS, values)).await?;
        let admins = app.admins.snapshot(&app.db).await?;
        let users = rows
            .iter()
            .map(|r| {
                let email: String = r.try_get("", "email")?;
                let teams: serde_json::Value = r.try_get("", "teams")?;
                Ok(AdminUser {
                    id: r.try_get("", "id")?,
                    is_admin: admins.contains(&email),
                    email,
                    name: r.try_get("", "name")?,
                    created_at: r.try_get("", "created_at")?,
                    last_sign_in_at: r.try_get("", "last_sign_in_at")?,
                    teams: serde_json::from_value(teams)
                        .map_err(|e| DbErr::Custom(format!("teams: {e}")))?,
                })
            })
            .collect::<Result<_, DbErr>>()?;
        Ok::<_, DbErr>(AdminUsers { total, users })
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "admin users"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct AdminTeam {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<FixedOffset>,
    pub members: i64,
    /// Connected social accounts.
    pub accounts: i64,
    /// Posts of any status but `deleted`.
    pub posts: i64,
    /// The owner's email (the longest-standing one when there are several).
    pub owner_email: Option<String>,
    /// The plan id (`scheduler`, `automation`), `null` when the team never had one.
    pub plan: Option<String>,
    /// `trialing`, `active`, `past_due` or `canceled`.
    pub plan_status: Option<String>,
    /// `stripe`, or `comp` for a free plan an admin gave.
    pub plan_provider: Option<String>,
    /// Bytes of uploads the team keeps now (`media_uploads`, an upload in progress counting what
    /// it may take).
    pub storage_used: i64,
    /// The team's upload budget in bytes: its own `storage_budget_bytes` when set, else
    /// `TEAM_STORAGE_BYTES`. 0 is unlimited.
    pub storage_budget: i64,
    /// The budget an admin set for this team alone (`storage_budget_bytes`), `null` while it
    /// uses `TEAM_STORAGE_BYTES`.
    pub storage_budget_override: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct AdminTeams {
    /// Teams matching `q`, whatever the page.
    pub total: i64,
    /// Newest first.
    pub teams: Vec<AdminTeam>,
}

const TEAMS: &str = "SELECT t.id, t.name, t.created_at, \
    (SELECT count(*) FROM team_user m WHERE m.team_id = t.id) AS members, \
    (SELECT count(*) FROM social_accounts a WHERE a.team_id = t.id) AS accounts, \
    (SELECT count(*) FROM posts p WHERE p.team_id = t.id AND p.status <> 'deleted') AS posts, \
    (SELECT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
      WHERE m.team_id = t.id AND m.role = 'owner' \
      ORDER BY m.created_at, u.id LIMIT 1) AS owner_email, \
    s.plan_id AS plan, s.status AS plan_status, s.provider AS plan_provider, \
    (SELECT coalesce(sum(u.size), 0)::bigint FROM media_uploads u \
      WHERE u.team_id = t.id) AS storage_used, \
    coalesce(t.storage_budget_bytes, $4::bigint) AS storage_budget, \
    t.storage_budget_bytes AS storage_budget_override \
    FROM teams t LEFT JOIN subscriptions s ON s.team_id = t.id WHERE t.name ILIKE $1 \
    ORDER BY t.created_at DESC, t.id DESC LIMIT $2 OFFSET $3";

/// Every team with its sizes. `q` matches the team name.
#[utoipa::path(get, path = "/admin/teams", tag = "admin", security(("session" = [])),
    params(ListQuery),
    responses((status = 200, body = AdminTeams), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn teams(
    State(app): State<AppState>,
    _: Admin,
    q: Result<Query<ListQuery>, QueryRejection>,
) -> Response {
    let Some((pattern, limit, offset)) = page(q) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        let count = "SELECT count(*) AS n FROM teams t WHERE t.name ILIKE $1";
        let total = total(&app, count, &pattern).await?;
        let default = app.team_storage_bytes;
        let values = [pattern.into(), limit.into(), offset.into(), default.into()];
        let rows = app.db.query_all_raw(stmt(TEAMS, values)).await?;
        let teams = rows
            .iter()
            .map(|r| {
                Ok(AdminTeam {
                    id: r.try_get("", "id")?,
                    name: r.try_get("", "name")?,
                    created_at: r.try_get("", "created_at")?,
                    members: r.try_get("", "members")?,
                    accounts: r.try_get("", "accounts")?,
                    posts: r.try_get("", "posts")?,
                    owner_email: r.try_get("", "owner_email")?,
                    plan: r.try_get("", "plan")?,
                    plan_status: r.try_get("", "plan_status")?,
                    plan_provider: r.try_get("", "plan_provider")?,
                    storage_used: r.try_get("", "storage_used")?,
                    storage_budget: r.try_get("", "storage_budget")?,
                    storage_budget_override: r.try_get("", "storage_budget_override")?,
                })
            })
            .collect::<Result<_, DbErr>>()?;
        Ok::<_, DbErr>(AdminTeams { total, teams })
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "admin teams"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct Approval {
    pub signup: AdminSignup,
    /// `sent`: the email went out. `failed`: it did not, and the approval stands (it is not
    /// sent again). `already_approved`: approved before, nothing was sent now.
    pub mail: String,
}

/// The invite mail: how to start, with a link to `{WEB_URL}/signup`.
async fn send_invite(app: &AppState, email: &str) -> Result<(), String> {
    let text = format!(
        "Good news: you are off the SocialReins waitlist and can now create your account.\n\n\
         How to start:\n\
         1. Open the link below and sign in with this email address. We email you a link, no password.\n\
         2. On the Plans page, pick a plan. A first plan starts with a 7-day free trial.\n\
         3. Connect a social account, then write a post and publish or schedule it.\n\n\
         Create my account:\n\n{}/signup\n\n\
         If you did not join the waitlist, ignore this email.\n",
        app.web_url
    );
    app.mailer
        .send(email, INVITE_SUBJECT, text, &app.web_url)
        .await
}

/// Approves a waitlist signup: its exact email may then sign up whatever the sign-up rules say,
/// and is told so by email (`send_invite`). Approving again changes nothing
/// and sends nothing.
#[utoipa::path(post, path = "/admin/waitlist/{id}/approve", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)),
    responses((status = 200, body = Approval), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 500, body = Error)))]
async fn approve(
    _: FromWeb,
    State(app): State<AppState>,
    _: Admin,
    Path(id): Path<Uuid>,
) -> Response {
    use waitlist_signups::{Column, Entity};
    let found = async {
        // One UPDATE claims the approval, so two calls at once send one email.
        let claimed = Entity::update_many()
            .col_expr(Column::ApprovedAt, Expr::value(Utc::now().fixed_offset()))
            .filter(Column::Id.eq(id))
            .filter(Column::ApprovedAt.is_null())
            .exec(&app.db)
            .await?;
        let row = Entity::find_by_id(id).one(&app.db).await?;
        Ok::<_, DbErr>((claimed.rows_affected == 1, row))
    };
    let (new, row) = match found.await {
        Ok((new, Some(row))) => (new, row),
        Ok((_, None)) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "waitlist approve"),
    };
    let mail = if new {
        match send_invite(&app, &row.email).await {
            Ok(()) => "sent",
            Err(e) => {
                tracing::error!(error = %e, "waitlist approval mail not sent");
                "failed"
            }
        }
    } else {
        "already_approved"
    };
    Json(Approval {
        signup: row.into(),
        mail: mail.into(),
    })
    .into_response()
}

/// Verified signups an admin has not approved yet.
fn not_invited() -> sea_orm::Select<waitlist_signups::Entity> {
    use waitlist_signups::Column;
    waitlist_signups::Entity::find()
        .filter(Column::VerifiedAt.is_not_null())
        .filter(Column::ApprovedAt.is_null())
}

#[derive(Deserialize, IntoParams)]
pub struct InviteQuery {
    /// How many to invite, 1 to 50.
    pub count: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct InvitePreview {
    /// Verified signups not yet invited.
    pub eligible: i64,
    /// How many invite emails may still go out in the next 24 hours.
    pub left_today: i64,
    /// The oldest `count` of them, oldest first: who `POST /admin/waitlist-invites` would invite.
    pub selected: Vec<AdminSignup>,
}

/// Who a batch of `count` invites would reach: the oldest verified signups not yet invited.
/// Changes nothing.
#[utoipa::path(get, path = "/admin/waitlist-invites", tag = "admin", security(("session" = [])),
    params(InviteQuery),
    responses((status = 200, body = InvitePreview), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn invite_preview(
    State(app): State<AppState>,
    _: Admin,
    q: Result<Query<InviteQuery>, QueryRejection>,
) -> Response {
    use waitlist_signups::Column;
    let count = match q {
        Ok(Query(InviteQuery { count: Some(n) })) if (1..=MAX_INVITE_BATCH as u64).contains(&n) => {
            n
        }
        _ => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_count"),
    };
    let found = async {
        let eligible = not_invited().count(&app.db).await?;
        let selected = not_invited()
            .order_by_asc(Column::CreatedAt)
            .order_by_asc(Column::Id)
            .limit(count)
            .all(&app.db)
            .await?;
        let sql = "SELECT count(*) AS n FROM rate_limit_hits \
                   WHERE bucket = $1 AND created_at > now() - interval '1 day'";
        let used: i64 = match app
            .db
            .query_one_raw(stmt(sql, [INVITE_BUCKET.into()]))
            .await?
        {
            Some(row) => row.try_get("", "n")?,
            None => 0,
        };
        Ok::<_, DbErr>(InvitePreview {
            eligible: eligible as i64,
            left_today: (INVITES_PER_DAY - used).max(0),
            selected: selected.into_iter().map(AdminSignup::from).collect(),
        })
    };
    match found.await {
        Ok(preview) => Json(preview).into_response(),
        Err(e) => internal(e, "waitlist invite preview"),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct InviteBody {
    /// The signups to invite, 1 to 50: the ids a preview listed.
    pub ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct Invited {
    /// Approved and mailed now.
    pub sent: u32,
    /// The mail failed: not approved, so a later batch may try them again.
    pub failed: u32,
    /// Not mailed because the daily cap was reached: not approved either.
    pub capped: u32,
    /// Unknown, not verified or already invited: left alone, not mailed again.
    pub skipped: u32,
    /// The mail provider did not answer in time: the mail may or may not have gone out, so the
    /// signup stays approved and is not mailed again. Tell them by hand.
    pub unsure: u32,
}

/// Invites the listed verified signups, oldest first: each is approved (it may sign up whatever
/// the sign-up rules say) and gets the invite mail. Nobody is mailed twice: one UPDATE claims
/// each approval, so a repeated or concurrent call skips the ones already invited. At most 100
/// invite mails per rolling 24 hours (`capped` beyond that). Needs a sign-in from the last 10
/// minutes (else `403 reauth_required`); `422 invalid_ids` for no ids or more than 50.
#[utoipa::path(post, path = "/admin/waitlist-invites", tag = "admin", security(("session" = [])),
    request_body = InviteBody,
    responses((status = 200, body = Invited), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 413, body = Error),
        (status = 415, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn invite(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<InviteBody>,
) -> Response {
    use waitlist_signups::Column;
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let mut ids = body.ids;
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() || ids.len() > MAX_INVITE_BATCH {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_ids");
    }
    let rows = not_invited()
        .filter(Column::Id.is_in(ids.clone()))
        .order_by_asc(Column::CreatedAt)
        .order_by_asc(Column::Id)
        .all(&app.db)
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => return internal(e, "waitlist invite"),
    };
    let mut done = Invited {
        sent: 0,
        failed: 0,
        capped: 0,
        skipped: (ids.len() - rows.len()) as u32,
        unsure: 0,
    };
    // A task of its own, so a browser that gives up waiting cannot stop the batch between a
    // claim and its mail.
    let sending = crate::mail::Sending::begin();
    let task = tokio::spawn(async move {
        let _sending = sending;
        for row in rows {
            if done.capped > 0 {
                done.capped += 1;
                continue;
            }
            // The cap hit comes first, so a capped signup is never approved, not even briefly.
            let caps = [(INVITE_BUCKET.to_owned(), INVITES_PER_DAY)];
            let reserved = match daily_reserve(&app.db, &caps).await {
                Ok(Some(ids)) => ids,
                Ok(None) => {
                    done.capped += 1;
                    continue;
                }
                Err(e) => {
                    tracing::error!(error = %e, "waitlist invite cap check failed");
                    done.failed += 1;
                    continue;
                }
            };
            let claimed = waitlist_signups::Entity::update_many()
                .col_expr(Column::ApprovedAt, Expr::value(Utc::now().fixed_offset()))
                .filter(Column::Id.eq(row.id))
                .filter(Column::ApprovedAt.is_null())
                .filter(Column::VerifiedAt.is_not_null())
                .exec(&app.db)
                .await;
            match claimed {
                Ok(r) if r.rows_affected == 1 => {}
                other => {
                    daily_refund(&app.db, &reserved).await;
                    match other {
                        Ok(_) => done.skipped += 1,
                        Err(e) => {
                            tracing::error!(error = %e, "waitlist invite claim failed");
                            done.failed += 1;
                        }
                    }
                    continue;
                }
            }
            match send_invite(&app, &row.email).await {
                Ok(()) => done.sent += 1,
                // The provider may have taken the mail before the timeout: keep the approval and
                // the cap hit rather than risk a second mail. The admin tells them by hand.
                Err(e) if e.ends_with("timeout") => {
                    tracing::warn!(error = %e, "waitlist invite mail unconfirmed");
                    done.unsure += 1;
                }
                Err(e) => {
                    tracing::error!(error = %e, "waitlist invite mail not sent");
                    daily_refund(&app.db, &reserved).await;
                    let undone = waitlist_signups::Entity::update_many()
                        .col_expr(
                            Column::ApprovedAt,
                            Expr::value(None::<DateTime<FixedOffset>>),
                        )
                        .filter(Column::Id.eq(row.id))
                        .exec(&app.db)
                        .await;
                    if let Err(e) = undone {
                        tracing::error!(error = %e, "waitlist invite unclaim failed");
                    }
                    done.failed += 1;
                }
            }
        }
        tracing::info!(
            sent = done.sent,
            failed = done.failed,
            capped = done.capped,
            skipped = done.skipped,
            unsure = done.unsure,
            "waitlist invites"
        );
        done
    });
    match task.await {
        Ok(done) => Json(done).into_response(),
        Err(e) => internal(e, "waitlist invite task"),
    }
}

/// Removes a waitlist signup, `204`. An approved email that has not signed up yet loses its
/// approval with it.
#[utoipa::path(delete, path = "/admin/waitlist/{id}", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
async fn remove(
    _: FromWeb,
    State(app): State<AppState>,
    _: Admin,
    Path(id): Path<Uuid>,
) -> Response {
    let deleted = waitlist_signups::Entity::delete_by_id(id)
        .exec(&app.db)
        .await;
    match deleted {
        Ok(r) if r.rows_affected == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "waitlist delete"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct PageReportRow {
    pub id: Uuid,
    /// `page` for a public post page, `wall` for a team's public wall.
    pub kind: String,
    /// The target's address: the page's `code` (`/p/{code}`), or the team's address now
    /// (`/wall/{target}`).
    pub target: String,
    pub team_id: Uuid,
    pub team: String,
    /// `phishing`, `spam`, `illegal` or `other`.
    pub reason: String,
    pub message: String,
    /// The reporter's email, when given.
    pub contact: Option<String>,
    pub created_at: DateTime<FixedOffset>,
    /// Reports about this target in all.
    pub reports: i64,
    /// Whether an admin took the page or the wall down.
    pub taken_down: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PageReports {
    pub reports: Vec<PageReportRow>,
}

const PAGE_REPORTS: &str = "SELECT r.id, r.kind, \
    CASE WHEN r.kind = 'wall' THEN coalesce(t.slug, t.code) ELSE r.target END AS target, \
    r.team_id, t.name AS team, r.reason, r.message, r.contact, r.created_at, \
    CASE WHEN r.kind = 'wall' THEN t.wall_hidden ELSE p.taken_down_at IS NOT NULL END AS taken_down, \
    (SELECT count(*) FROM page_reports x WHERE x.kind = r.kind AND \
        CASE WHEN r.kind = 'wall' THEN x.team_id = r.team_id ELSE x.page_id = r.page_id END) \
        AS reports \
    FROM page_reports r JOIN teams t ON t.id = r.team_id \
    LEFT JOIN post_pages p ON p.id = r.page_id \
    ORDER BY r.created_at DESC, r.id DESC LIMIT 200";

/// The latest 200 reports of public pages and walls ("Report this page", "Report this wall"),
/// newest first.
#[utoipa::path(get, path = "/admin/page-reports", tag = "admin", security(("session" = [])),
    responses((status = 200, body = PageReports), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
async fn page_reports(State(app): State<AppState>, _: Admin) -> Response {
    let found = async {
        let rows = app.db.query_all_raw(stmt(PAGE_REPORTS, [])).await?;
        rows.iter()
            .map(|r| {
                Ok(PageReportRow {
                    id: r.try_get("", "id")?,
                    kind: r.try_get("", "kind")?,
                    target: r.try_get("", "target")?,
                    team_id: r.try_get("", "team_id")?,
                    team: r.try_get("", "team")?,
                    reason: r.try_get("", "reason")?,
                    message: r.try_get("", "message")?,
                    contact: r.try_get("", "contact")?,
                    created_at: r.try_get("", "created_at")?,
                    reports: r.try_get("", "reports")?,
                    taken_down: r.try_get("", "taken_down")?,
                })
            })
            .collect::<Result<Vec<_>, DbErr>>()
    };
    match found.await {
        Ok(reports) => Json(PageReports { reports }).into_response(),
        Err(e) => internal(e, "admin page reports"),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct TakeDown {
    /// `true` switches the page off for everyone, `false` gives it back.
    pub taken_down: bool,
}

/// Takes the public page with `code` down, or gives it back: the public route answers `404`
/// whatever the team's own switch says, and the team cannot undo it. `204`; `404` for an unknown
/// code.
#[utoipa::path(put, path = "/admin/pages/{code}/takedown", tag = "admin",
    security(("session" = [])), params(("code" = String, Path,)), request_body = TakeDown,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
async fn take_down(
    _: FromWeb,
    State(app): State<AppState>,
    _: Admin,
    Path(code): Path<String>,
    Body(body): Body<TakeDown>,
) -> Response {
    let sql = "UPDATE post_pages SET taken_down_at = CASE WHEN $2 THEN COALESCE(taken_down_at, now()) END \
               WHERE code = $1";
    let done = app
        .db
        .execute_raw(stmt(sql, [code.into(), body.taken_down.into()]))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "page takedown"),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct DisableShortLink {
    /// `true` switches the link off for everyone, `false` gives it back.
    pub disabled: bool,
}

/// A short link as the console sees it after a change.
#[derive(Serialize, ToSchema)]
pub struct AdminShortLink {
    pub code: String,
    /// Where the link goes.
    pub url: String,
    pub disabled: bool,
    /// The team's slug, else its code.
    pub team: String,
    pub platform: String,
    /// Clicks counted so far, all days together.
    pub clicks: i64,
}

/// Switches the short link `code` off, or back on, for a phishing report: while off,
/// `GET /public/short-links/{code}` answers `410 gone` and counts nothing, and the team cannot
/// undo it. The code stays the post's, so publishing the post again sends the same dead link.
/// `404` for an unknown code.
#[utoipa::path(put, path = "/admin/short-links/{code}", tag = "admin",
    security(("session" = [])), params(("code" = String, Path,)),
    request_body = DisableShortLink,
    responses((status = 200, body = AdminShortLink), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 500, body = Error)))]
async fn disable_short_link(
    _: FromWeb,
    State(app): State<AppState>,
    current: Admin,
    Path(code): Path<String>,
    Body(body): Body<DisableShortLink>,
) -> Response {
    let sql = "UPDATE short_links l \
               SET disabled_at = CASE WHEN $2 THEN COALESCE(l.disabled_at, now()) END \
               FROM teams t WHERE l.code = $1 AND t.id = l.team_id \
               RETURNING l.url, l.platform, COALESCE(t.slug, t.code) AS team, \
                 COALESCE((SELECT sum(c.clicks) FROM short_link_clicks c WHERE c.link_id = l.id), 0)::bigint \
                   AS clicks";
    let done = app
        .db
        .query_one_raw(stmt(sql, [code.clone().into(), body.disabled.into()]))
        .await;
    let row = match done {
        Ok(Some(row)) => row,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "short link disable"),
    };
    let read = (|| {
        Ok::<_, DbErr>(AdminShortLink {
            url: row.try_get("", "url")?,
            platform: row.try_get("", "platform")?,
            team: row.try_get("", "team")?,
            clicks: row.try_get("", "clicks")?,
            disabled: body.disabled,
            code: code.clone(),
        })
    })();
    match read {
        Ok(link) => {
            tracing::info!(
                admin = %current.0.0.email,
                code = %link.code,
                team = %link.team,
                disabled = body.disabled,
                "short link switch"
            );
            Json(link).into_response()
        }
        Err(e) => internal(e, "short link disable"),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct HideWall {
    /// `true` takes the wall down for everyone, `false` gives it back.
    pub hidden: bool,
}

/// Takes the public wall of `team` (slug or code) down, or gives it back: the public route
/// answers `404` while it is down, and the team cannot undo it. `204`; `404` for an unknown team.
#[utoipa::path(put, path = "/admin/walls/{team}/takedown", tag = "admin",
    security(("session" = [])), params(("team" = String, Path,)), request_body = HideWall,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
async fn hide_wall(
    _: FromWeb,
    State(app): State<AppState>,
    current: Admin,
    Path(team): Path<String>,
    Body(body): Body<HideWall>,
) -> Response {
    let named = team.trim().to_ascii_lowercase();
    let sql = "UPDATE teams SET wall_hidden = $2, \
               wall_hidden_at = CASE WHEN $2 THEN COALESCE(wall_hidden_at, now()) END \
               WHERE code = $1 OR lower(slug) = $1";
    let done = app
        .db
        .execute_raw(stmt(sql, [named.clone().into(), body.hidden.into()]))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => {
            tracing::info!(
                admin = %current.0.0.email,
                team = %named,
                hidden = body.hidden,
                "wall take-down"
            );
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "wall takedown"),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct NewCredits {
    /// `x` or `ai`.
    pub kind: String,
    /// 1 to 1,000,000.
    pub amount: i64,
}

#[derive(Serialize, ToSchema)]
pub struct CreditsGranted {
    /// The team's balance of that kind now.
    pub balance: i64,
}

#[derive(Deserialize, ToSchema)]
pub struct CompPlan {
    /// `scheduler` or `automation`.
    pub plan: String,
}

/// Gives a team a comped plan: free, no Stripe, no end (`provider = 'comp'`, `active`). For the
/// early teams billing must not lock out. Never over a live paid (Stripe) plan: `409
/// has_paid_plan`. `422 invalid_plan`, `404` for an unknown team. Recent sign-in.
#[utoipa::path(put, path = "/admin/teams/{id}/plan", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)), request_body = CompPlan,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 409, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
async fn comp_plan(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(id): Path<Uuid>,
    Body(body): Body<CompPlan>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    if !matches!(body.plan.as_str(), "scheduler" | "automation" | "agency") {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_plan");
    }
    let done = async {
        let known = app
            .db
            .query_one_raw(stmt("SELECT 1 FROM teams WHERE id = $1", [id.into()]))
            .await?;
        if known.is_none() {
            return Ok(Some(reply(StatusCode::NOT_FOUND, "not_found")));
        }
        // A live Stripe plan is left alone: the team pays for it.
        let written = app
            .db
            .execute_raw(stmt(
                "INSERT INTO subscriptions (team_id, plan_id, status, provider) \
                 VALUES ($1, $2, 'active', 'comp') \
                 ON CONFLICT (team_id) DO UPDATE SET plan_id = EXCLUDED.plan_id, status = 'active', \
                   provider = 'comp', provider_customer_id = subscriptions.provider_customer_id, \
                   provider_subscription_id = NULL, trial_ends_at = NULL, current_period_end = NULL, \
                   cancel_at_period_end = false, updated_at = now() \
                 WHERE subscriptions.provider IS DISTINCT FROM 'stripe' \
                   OR subscriptions.status NOT IN ('trialing', 'active', 'past_due')",
                [id.into(), body.plan.clone().into()],
            ))
            .await?
            .rows_affected();
        Ok::<_, DbErr>((written == 0).then(|| reply(StatusCode::CONFLICT, "has_paid_plan")))
    };
    match done.await {
        Ok(Some(res)) => res,
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e, "comp plan"),
    }
}

/// Ends a team's comped plan (a paid one is ended in Stripe, not here). `404` when the team has
/// no live comped plan. Recent sign-in.
#[utoipa::path(delete, path = "/admin/teams/{id}/plan", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
async fn end_comp_plan(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(id): Path<Uuid>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let ended = app
        .db
        .execute_raw(stmt(
            "UPDATE subscriptions SET status = 'canceled', updated_at = now() \
             WHERE team_id = $1 AND provider = 'comp' AND status = 'active'",
            [id.into()],
        ))
        .await;
    match ended {
        Ok(r) if r.rows_affected() == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "comp plan end"),
    }
}

/// Adds credits to a team by hand (until purchases exist). Each call adds them again. Needs a
/// sign-in from the last 10 minutes (else `403 reauth_required`). `422 invalid_credits` for
/// another kind or an amount outside 1 to 1,000,000; `404` for an unknown team.
#[utoipa::path(post, path = "/admin/teams/{id}/credits", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)), request_body = NewCredits,
    responses((status = 201, body = CreditsGranted), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
async fn grant_credits(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(id): Path<Uuid>,
    Body(body): Body<NewCredits>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let kind = match body.kind.as_str() {
        "x" => crate::billing::Kind::X,
        "ai" => crate::billing::Kind::Ai,
        _ => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_credits"),
    };
    if !(1..=1_000_000).contains(&body.amount) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_credits");
    }
    let found = app
        .db
        .query_one_raw(stmt("SELECT 1 FROM teams WHERE id = $1", [id.into()]))
        .await;
    match found {
        Ok(Some(_)) => {}
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "credit grant"),
    }
    let granted = async {
        crate::billing::grant(&app.db, id, kind, body.amount, "admin grant", None).await?;
        crate::billing::balance(&app.db, id, kind).await
    };
    match granted.await {
        Ok(balance) => (StatusCode::CREATED, Json(CreditsGranted { balance })).into_response(),
        Err(e) => internal(e, "credit grant"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct SignupSettings {
    /// `open`: anyone may sign up. `closed`: nobody new. `domains`: only the listed domains and
    /// addresses. `OWNER_EMAIL`, invited emails and approved waitlist emails pass in every mode.
    pub mode: String,
    /// Email domains and whole email addresses, lowercase. Only mode `domains` uses them (and
    /// `closed` on a server with no account and no `OWNER_EMAIL`, for the first sign-up).
    pub domains: Vec<String>,
    /// `saved` once set here, else `env`: `REGISTRATION_DISABLED` and `SIGNUP_DOMAINS` apply.
    pub source: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewSignupSettings {
    /// `open`, `closed` or `domains`.
    pub mode: String,
    /// At most 50 domains or email addresses; trimmed, lowercased and deduplicated. Mode
    /// `domains` needs at least one.
    #[serde(default)]
    pub domains: Vec<String>,
}

/// The sign-up rules in force.
#[utoipa::path(get, path = "/admin/settings/signup", tag = "admin", security(("session" = [])),
    responses((status = 200, body = SignupSettings), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
async fn signup_settings(State(app): State<AppState>, _: Admin) -> Response {
    match signup_rules(&app).await {
        Ok(rules) => Json(SignupSettings {
            mode: rules.mode,
            domains: rules.domains,
            source: if rules.saved { "saved" } else { "env" }.into(),
        })
        .into_response(),
        Err(e) => internal(e, "signup settings"),
    }
}

/// Saves the sign-up rules, which then replace `REGISTRATION_DISABLED` and `SIGNUP_DOMAINS`.
/// Needs a sign-in from the last 10 minutes (else `403 reauth_required`). `422 invalid_mode`
/// for an unknown mode, `422 invalid_domains` for an entry that is neither a domain nor an
/// email address, more than 50 entries, or mode `domains` with none.
#[utoipa::path(put, path = "/admin/settings/signup", tag = "admin", security(("session" = [])),
    request_body = NewSignupSettings,
    responses((status = 200, body = SignupSettings), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 413, body = Error),
        (status = 415, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn save_signup_settings(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<NewSignupSettings>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    if !["open", "closed", "domains"].contains(&body.mode.as_str()) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_mode");
    }
    let invalid = || reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_domains");
    let mut domains = Vec::new();
    for raw in &body.domains {
        let Ok(entry) = signup_entry(&raw.trim().to_lowercase()) else {
            return invalid();
        };
        if !domains.contains(&entry) {
            domains.push(entry);
        }
    }
    if domains.len() > MAX_SIGNUP_DOMAINS || (body.mode == "domains" && domains.is_empty()) {
        return invalid();
    }
    let sql = "INSERT INTO signup_settings (mode, domains) VALUES ($1, $2) \
               ON CONFLICT (id) DO UPDATE \
               SET mode = EXCLUDED.mode, domains = EXCLUDED.domains, updated_at = now()";
    let values = [body.mode.clone().into(), serde_json::json!(domains).into()];
    match app.db.execute_raw(stmt(sql, values)).await {
        Ok(_) => Json(SignupSettings {
            mode: body.mode,
            domains,
            source: "saved".into(),
        })
        .into_response(),
        Err(e) => internal(e, "signup settings save"),
    }
}

/// An extra value of a social app that is kept sealed and never given back.
#[derive(Serialize, ToSchema)]
pub struct AppExtra {
    /// The key to send in `extra`.
    pub name: String,
    pub label: String,
    /// A value is saved here. One from the server's settings is not shown.
    pub set: bool,
}

/// The app registered at one network, as an install uses it to connect accounts.
#[derive(Serialize, ToSchema)]
pub struct SocialApp {
    /// `meta`, `threads`, `linkedin`, `x`, `tiktok`, `pinterest` or `google` (which also serves
    /// YouTube and sign-in with Google).
    pub provider: String,
    pub name: String,
    /// Accounts of this network can be connected now.
    pub configured: bool,
    /// `saved` (set here, replacing the server's settings), `env` (the server's environment) or
    /// `none`.
    pub source: String,
    /// The app's id (shown: it is in every authorize link), when set up.
    pub client_id: Option<String>,
    /// A secret is in use, from either source. It is never returned.
    pub has_secret: bool,
    /// What the network's app form calls the id and the secret, for the page's fields.
    pub id_label: String,
    pub secret_label: String,
    /// The first of `redirect_uris`: the address to paste into the network's app.
    pub redirect_uri: String,
    /// Every address the app must allow (Google's also lists the sign-in one).
    pub redirect_uris: Vec<String>,
    /// The network's developer console, where the app is made.
    pub docs_url: String,
    /// Optional extra values: Meta's and Threads' webhook verify token.
    pub extra: Vec<AppExtra>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewSocialApp {
    /// The app's id, 1 to 200 characters without spaces.
    pub client_id: String,
    /// The app's secret, up to 500 characters without spaces. Left out or blank, the saved secret
    /// stays (`422 client_secret_required` when none is saved here).
    #[serde(default)]
    pub client_secret: Option<String>,
    /// Only for the networks that list an `extra` field: up to 200 characters without spaces.
    /// Left out, the saved value stays; an empty string clears it.
    #[serde(default)]
    pub extra: Option<String>,
}

fn social_app(app: &AppState, s: Status) -> SocialApp {
    let uris: Vec<String> = s
        .network
        .callbacks
        .iter()
        .map(|c| format!("{}{c}", app.brain_url))
        .collect();
    SocialApp {
        provider: s.network.key.into(),
        name: s.network.name.into(),
        configured: s.source != crate::provider_apps::Source::None,
        source: s.source.as_str().into(),
        has_secret: s.source != crate::provider_apps::Source::None,
        client_id: s.client_id,
        id_label: s.network.id_label.into(),
        secret_label: s.network.secret_label.into(),
        redirect_uri: uris.first().cloned().unwrap_or_default(),
        redirect_uris: uris,
        docs_url: s.network.docs_url.into(),
        extra: s
            .network
            .extra
            .iter()
            .map(|&(name, label)| AppExtra {
                name: name.into(),
                label: label.into(),
                set: s.extra_set,
            })
            .collect(),
    }
}

fn social_app_error(e: SaveError, what: &str) -> Response {
    match e {
        SaveError::Unknown => reply(StatusCode::NOT_FOUND, "not_found"),
        SaveError::Invalid(code) => reply(StatusCode::UNPROCESSABLE_ENTITY, code),
        SaveError::Db(e) => internal(e, what),
    }
}

/// The apps registered at each network that needs one, and where each comes from: saved here
/// or the server's environment. Secrets are never returned.
#[utoipa::path(get, path = "/admin/settings/apps", tag = "admin", security(("session" = [])),
    responses((status = 200, body = [SocialApp]), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
async fn social_apps(State(app): State<AppState>, _: Admin) -> Response {
    match app.provider_apps.statuses(&app.db).await {
        Ok(list) => Json(
            list.into_iter()
                .map(|s| social_app(&app, s))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => internal(e, "social apps"),
    }
}

/// Saves the app of one network. It replaces the server's settings for that network and applies
/// at once, with no restart (other replicas follow within a minute; Google sign-in included).
/// The secret is sealed with `ENCRYPTION_KEY` and never returned. Needs a sign-in from the last
/// 10 minutes (else `403 reauth_required`). `422`: `invalid_client_id`, `invalid_client_secret`,
/// `invalid_extra`, `client_secret_required`; `404` for a network that has no app to set.
#[utoipa::path(put, path = "/admin/settings/apps/{provider}", tag = "admin",
    security(("session" = [])), params(("provider" = String, Path,)), request_body = NewSocialApp,
    responses((status = 200, body = SocialApp), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
async fn save_social_app(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(provider): Path<String>,
    Body(body): Body<NewSocialApp>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let input = Input {
        client_id: body.client_id,
        client_secret: body.client_secret,
        extra: body.extra,
    };
    match app
        .provider_apps
        .save(&app.db, &provider, current.0.id, input)
        .await
    {
        Ok(status) => {
            tracing::info!(admin = %current.0.email, provider, "social app saved");
            Json(social_app(&app, status)).into_response()
        }
        Err(e) => social_app_error(e, "social app save"),
    }
}

/// Removes the app saved for one network: the server's settings apply again (`source` `env`), or
/// the network is off (`none`). `200` with the app as it stands, also when nothing was saved.
/// Needs a sign-in from the last 10 minutes.
#[utoipa::path(delete, path = "/admin/settings/apps/{provider}", tag = "admin",
    security(("session" = [])), params(("provider" = String, Path,)),
    responses((status = 200, body = SocialApp), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 500, body = Error)))]
async fn remove_social_app(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(provider): Path<String>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    match app.provider_apps.remove(&app.db, &provider).await {
        Ok(status) => {
            tracing::info!(admin = %current.0.email, provider, "social app removed");
            Json(social_app(&app, status)).into_response()
        }
        Err(e) => social_app_error(e, "social app remove"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct AdminEntry {
    pub email: String,
    /// `env` (`ADMIN_EMAILS`), `owner` (`OWNER_EMAIL`), `saved` (named in the console) or
    /// `first_user` (nobody is named, so the oldest account is the admin).
    pub source: String,
    /// Only the ones named in the console can be removed here.
    pub removable: bool,
}

#[derive(Serialize, ToSchema)]
pub struct AdminList {
    /// Every site admin now.
    pub admins: Vec<AdminEntry>,
    /// `first_user` while nobody is named: the admin is only the oldest account, and the console
    /// should say so and ask for a name. `null` otherwise.
    pub notice: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewAdmin {
    /// An email address; it need not belong to a user yet.
    pub email: String,
}

async fn admin_list(app: &AppState) -> Response {
    match app.admins.list(&app.db).await {
        Ok(list) => {
            let first = list.iter().any(|e| e.source == Source::FirstUser);
            Json(AdminList {
                notice: first.then(|| Source::FirstUser.as_str().to_owned()),
                admins: list
                    .into_iter()
                    .map(|e| AdminEntry {
                        email: e.email,
                        removable: e.source == Source::Saved,
                        source: e.source.as_str().to_owned(),
                    })
                    .collect(),
            })
            .into_response()
        }
        Err(e) => internal(e, "admins"),
    }
}

/// The site admins and where each comes from: `ADMIN_EMAILS`, `OWNER_EMAIL`, the ones named in the
/// console, or, while nobody is named, the oldest account (`notice` `first_user`).
#[utoipa::path(get, path = "/admin/admins", tag = "admin", security(("session" = [])),
    responses((status = 200, body = AdminList), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
async fn admins(State(app): State<AppState>, _: Admin) -> Response {
    admin_list(&app).await
}

/// Names an admin. The email need not belong to a user yet: it may sign up, whatever the sign-up
/// rules say, and is an admin from then on. Naming one twice changes nothing. Needs a sign-in from
/// the last 10 minutes (else `403 reauth_required`); `422 invalid_email`.
#[utoipa::path(post, path = "/admin/admins", tag = "admin", security(("session" = [])),
    request_body = NewAdmin,
    responses((status = 200, body = AdminList), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 413, body = Error),
        (status = 415, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn add_admin(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<NewAdmin>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let Some(email) = socialreins_core::email::normalize(&body.email) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_email");
    };
    if let Err(e) = app.admins.add(&app.db, &email, current.0.id).await {
        return internal(e, "admin add");
    }
    tracing::info!(admin = %current.0.email, added = %email, "admin named");
    admin_list(&app).await
}

/// Takes an admin named in the console off the list. `422 set_by_server` for one set by
/// `ADMIN_EMAILS` or `OWNER_EMAIL`, `422 last_admin` for the only one named; a name that is not
/// there is no error. Needs a sign-in from the last 10 minutes.
#[utoipa::path(delete, path = "/admin/admins/{email}", tag = "admin",
    security(("session" = [])), params(("email" = String, Path,)),
    responses((status = 200, body = AdminList), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
async fn remove_admin(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(email): Path<String>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    // Not an address: nobody was named that.
    let Some(email) = socialreins_core::email::normalize(&email) else {
        return admin_list(&app).await;
    };
    match app.admins.remove(&app.db, &email).await {
        Ok(()) => {
            tracing::info!(admin = %current.0.email, removed = %email, "admin removed");
            admin_list(&app).await
        }
        Err(RemoveError::SetByServer) => reply(StatusCode::UNPROCESSABLE_ENTITY, "set_by_server"),
        Err(RemoveError::LastAdmin) => reply(StatusCode::UNPROCESSABLE_ENTITY, "last_admin"),
        Err(RemoveError::Db(e)) => internal(e, "admin remove"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct ServerSetting {
    /// The key to save it under, such as `mail.from`.
    pub key: String,
    pub label: String,
    /// What it is for and where to find it, in plain words.
    pub help: String,
    /// A secret is sealed and never returned: only `has_value` says one is in use.
    pub secret: bool,
    /// The environment variable this replaces.
    pub env: String,
    /// Only takes effect after the server restarts.
    pub restart: bool,
    /// `saved` here, `env` (the server's own settings) or `none`.
    pub source: String,
    pub has_value: bool,
    /// The value, for a setting that is not a secret; `null` otherwise.
    pub value: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ServerSettingGroup {
    pub group: String,
    pub label: String,
    pub help: String,
    /// The email group: a mail provider is set up (not the log). The AI group: the server has a
    /// key of its own. The billing group: the running server charges for plans. The site group: Turnstile is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
    /// The email group: `resend`, `smtp` or `log`. The storage group: `bucket` or `disk`, what
    /// the running server uses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// A group with settings that need a restart: they changed since the server started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_pending: Option<bool>,
    pub settings: Vec<ServerSetting>,
}

#[derive(Serialize, ToSchema)]
pub struct ServerSettings {
    pub groups: Vec<ServerSettingGroup>,
}

fn server_settings(app: &AppState) -> ServerSettings {
    let groups = settings::GROUPS
        .iter()
        .map(|g| {
            let email = g.key == "email";
            let storage = g.key == "storage";
            ServerSettingGroup {
                group: g.key.to_owned(),
                label: g.label.to_owned(),
                help: g.help.to_owned(),
                configured: if email {
                    Some(app.settings.mail_provider() != "log")
                } else {
                    match g.key {
                        "ai" => Some(app.ai.key().is_some()),
                        "billing" => Some(app.billing_enabled && app.stripe.configured()),
                        "site" => Some(app.turnstile.is_some()),
                        _ => None,
                    }
                },
                provider: if email {
                    Some(app.settings.mail_provider().to_owned())
                } else {
                    storage.then(|| {
                        if app.media.dir.is_some() {
                            "disk"
                        } else {
                            "bucket"
                        }
                        .to_owned()
                    })
                },
                restart_pending: settings::DEFS
                    .iter()
                    .any(|d| d.group == g.key && d.restart)
                    .then(|| app.settings.restart_pending(g.key)),
                settings: app
                    .settings
                    .statuses(g.key)
                    .into_iter()
                    .map(|s| ServerSetting {
                        key: s.def.key.to_owned(),
                        label: s.def.label.to_owned(),
                        help: s.def.help.to_owned(),
                        secret: s.def.secret,
                        env: s.def.env.to_owned(),
                        restart: s.def.restart,
                        source: s.source.map_or("none", settings::Source::as_str).to_owned(),
                        has_value: s.has_value,
                        value: s.value,
                    })
                    .collect(),
            }
        })
        .collect();
    ServerSettings { groups }
}

fn settings_error(e: SettingsError, what: &str) -> Response {
    match e {
        SettingsError::Unknown => reply(StatusCode::NOT_FOUND, "not_found"),
        SettingsError::Invalid(code) => reply(StatusCode::UNPROCESSABLE_ENTITY, code),
        SettingsError::Db(e) => internal(e, what),
    }
}

/// Every setting an admin can save here instead of an environment variable, by group, with where
/// each value comes from (`saved` here, `env`, or `none`). A secret is never returned.
#[utoipa::path(get, path = "/admin/server-settings", tag = "admin", security(("session" = [])),
    responses((status = 200, body = ServerSettings), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
async fn server_settings_list(State(app): State<AppState>, _: Admin) -> Response {
    Json(server_settings(&app)).into_response()
}

#[derive(Deserialize, ToSchema)]
pub struct NewServerSettings {
    /// Key to value. A blank value clears a setting that is not a secret and keeps a secret.
    pub values: std::collections::BTreeMap<String, String>,
}

/// Saves settings together, all or none, and applies them at once with no restart (other replicas
/// follow within a minute). Needs a sign-in from the last 10 minutes (else `403 reauth_required`).
/// `404` for a key that is not a setting; `422`: `invalid_value`, `mail_from_required` (a mail
/// provider needs the address it sends from).
#[utoipa::path(put, path = "/admin/server-settings", tag = "admin", security(("session" = [])),
    request_body = NewServerSettings,
    responses((status = 200, body = ServerSettings), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
async fn save_server_settings(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<NewServerSettings>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let keys: Vec<String> = body.values.keys().cloned().collect();
    match app.settings.save(&app.db, current.0.id, body.values).await {
        Ok(()) => {
            tracing::info!(admin = %current.0.email, ?keys, "server settings saved");
            Json(server_settings(&app)).into_response()
        }
        Err(e) => settings_error(e, "server settings save"),
    }
}

/// Takes a saved setting away: the environment's value applies again. `200` also when nothing was
/// saved; `404` for a key that is not a setting; `422 mail_from_required` when it would leave a
/// mail provider without its address. Needs a sign-in from the last 10 minutes.
#[utoipa::path(delete, path = "/admin/server-settings/{key}", tag = "admin",
    security(("session" = [])), params(("key" = String, Path,)),
    responses((status = 200, body = ServerSettings), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
async fn remove_server_setting(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(key): Path<String>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    match app.settings.remove(&app.db, &key).await {
        Ok(()) => {
            tracing::info!(admin = %current.0.email, key, "server setting removed");
            Json(server_settings(&app)).into_response()
        }
        Err(e) => settings_error(e, "server setting remove"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct TestMailSent {
    pub ok: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct TestMail {
    /// Where to send the test mail, usually the admin's own address.
    pub to: String,
}

/// Sends a test mail through the mail provider now in force, so an admin can see it works.
/// `422 mail_not_configured` while mail only goes to the log, `422 invalid_email`, `502
/// mail_failed` when the provider refused it or could not be reached. Needs a sign-in from the
/// last 10 minutes.
#[utoipa::path(post, path = "/admin/server-settings/email/test", tag = "admin",
    security(("session" = [])), request_body = TestMail,
    responses((status = 200, body = TestMailSent), (status = 400, body = Error), (status = 401, body = Error),
        (status = 403, body = Error), (status = 413, body = Error), (status = 415, body = Error),
        (status = 422, body = Error), (status = 502, body = Error), (status = 500, body = Error)))]
async fn send_test_mail(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<TestMail>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let Some(to) = socialreins_core::email::normalize(&body.to) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_email");
    };
    if app.settings.mail_provider() == "log" {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "mail_not_configured");
    }
    let text = "This is a test email from your SocialReins server. If you can read it, mail works."
        .to_owned();
    match app
        .mailer
        .send(&to, "SocialReins test email", text, &app.web_url)
        .await
    {
        Ok(()) => Json(TestMailSent { ok: true }).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "test mail not sent");
            reply(StatusCode::BAD_GATEWAY, "mail_failed")
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct StorageChecked {
    pub ok: bool,
    /// What was tried: the saved `bucket`, or the server's `disk`.
    pub provider: String,
}

/// Tries the media storage the saved settings name (the bucket, once the server has restarted
/// with it) or, with no bucket, the disk the server uses: writes, reads and deletes one small
/// file. `422 invalid_value` when the saved bucket cannot be built, `502 storage_failed` when the
/// storage refused the file or could not be reached. Needs a sign-in from the last 10 minutes.
#[utoipa::path(post, path = "/admin/server-settings/storage/test", tag = "admin",
    security(("session" = [])),
    responses((status = 200, body = StorageChecked), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 502, body = Error),
        (status = 500, body = Error)))]
async fn test_storage(_: FromWeb, State(app): State<AppState>, Admin(current): Admin) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let (store, provider) = match app.settings.storage() {
        Ok(Some(params)) => {
            // A short wait with one retry: an admin waits for this answer.
            match crate::config::s3_store(&params, std::time::Duration::from_secs(15), Some(1)) {
                Ok(store) => (store, "bucket"),
                Err(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_value"),
            }
        }
        Ok(None) => (app.media.store.clone(), "disk"),
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    match crate::media::probe_store(store.as_ref()).await {
        Ok(()) => Json(StorageChecked {
            ok: true,
            provider: provider.to_owned(),
        })
        .into_response(),
        Err(e) => {
            tracing::warn!(error = %e, provider, "storage test failed");
            reply(StatusCode::BAD_GATEWAY, "storage_failed")
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct NewStorageBudget {
    /// Bytes: 0 is unlimited for this team, and the most is 1 TiB (1099511627776). `null`
    /// clears the team's own budget, which returns it to `TEAM_STORAGE_BYTES`.
    pub bytes: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct TeamStorage {
    /// Bytes of uploads the team keeps now (an upload in progress counts what it may take).
    pub used: i64,
    /// The budget in force after the change: the team's own, else `TEAM_STORAGE_BYTES`.
    /// 0 is unlimited.
    pub budget: i64,
}

/// Sets a team's own upload storage budget, or clears it (`bytes: null`). Past the budget a new
/// upload is refused (`413 storage_limit`); it never deletes what is stored. `422
/// invalid_storage_budget` outside 0 to 1 TiB, `404` for an unknown team, and a sign-in from the
/// last 10 minutes (else `403 reauth_required`), like the console's other writes.
#[utoipa::path(put, path = "/admin/teams/{id}/storage-budget", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)), request_body = NewStorageBudget,
    responses((status = 200, body = TeamStorage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
async fn storage_budget(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(id): Path<Uuid>,
    Body(body): Body<NewStorageBudget>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    if body
        .bytes
        .is_some_and(|n| !(0..=crate::http::handlers::uploads::MAX_STORAGE_BYTES).contains(&n))
    {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_storage_budget");
    }
    let done = async {
        let written = app
            .db
            .execute_raw(stmt(
                "UPDATE teams SET storage_budget_bytes = $2 WHERE id = $1",
                [id.into(), body.bytes.into()],
            ))
            .await?
            .rows_affected();
        if written == 0 {
            return Ok(None);
        }
        let row = app
            .db
            .query_one_raw(stmt(
                "SELECT (SELECT coalesce(sum(size), 0)::bigint FROM media_uploads \
                    WHERE team_id = $1) AS used, \
                 coalesce(storage_budget_bytes, $2::bigint) AS budget FROM teams WHERE id = $1",
                [id.into(), app.team_storage_bytes.into()],
            ))
            .await?
            .ok_or_else(|| DbErr::Custom("team went away".into()))?;
        Ok::<_, DbErr>(Some(TeamStorage {
            used: row.try_get("", "used")?,
            budget: row.try_get("", "budget")?,
        }))
    };
    match done.await {
        Ok(Some(storage)) => {
            tracing::info!(
                admin = %current.0.email,
                team = %id,
                bytes = ?body.bytes,
                "team storage budget set"
            );
            Json(storage).into_response()
        }
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "storage budget"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(overview))
        .routes(routes!(users))
        .routes(routes!(teams))
        .routes(routes!(approve))
        .routes(routes!(invite_preview, invite))
        .routes(routes!(grant_credits))
        .routes(routes!(comp_plan, end_comp_plan))
        .routes(routes!(storage_budget))
        .routes(routes!(remove))
        .routes(routes!(page_reports, take_down))
        .routes(routes!(hide_wall))
        .routes(routes!(disable_short_link))
        .routes(routes!(signup_settings, save_signup_settings))
        .routes(routes!(social_apps))
        .routes(routes!(admins, add_admin))
        .routes(routes!(server_settings_list, save_server_settings))
        .routes(routes!(remove_server_setting))
        .routes(routes!(send_test_mail))
        .routes(routes!(test_storage))
        .routes(routes!(remove_admin))
        .routes(routes!(save_social_app, remove_social_app))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get(
            "/v1/admin/overview",
            v1(super::MAX_ADMIN_BODY_BYTES),
            overview,
        ),
        Route::get("/v1/admin/users", v1(super::MAX_ADMIN_BODY_BYTES), users),
        Route::get("/v1/admin/teams", v1(super::MAX_ADMIN_BODY_BYTES), teams),
        Route::get(
            "/v1/admin/waitlist-invites",
            v1(super::MAX_ADMIN_BODY_BYTES),
            invite_preview,
        ),
        Route::get(
            "/v1/admin/page-reports",
            v1(super::MAX_ADMIN_BODY_BYTES),
            page_reports,
        ),
        Route::get(
            "/v1/admin/settings/signup",
            v1(super::MAX_ADMIN_BODY_BYTES),
            signup_settings,
        ),
        Route::get(
            "/v1/admin/settings/apps",
            v1(super::MAX_ADMIN_BODY_BYTES),
            social_apps,
        ),
        Route::get("/v1/admin/admins", v1(super::MAX_ADMIN_BODY_BYTES), admins),
        Route::get(
            "/v1/admin/server-settings",
            v1(super::MAX_ADMIN_BODY_BYTES),
            server_settings_list,
        ),
        Route::post(
            "/v1/admin/waitlist/{id}/approve",
            v1(super::MAX_ADMIN_BODY_BYTES),
            approve,
        ),
        Route::post(
            "/v1/admin/waitlist-invites",
            v1(super::MAX_ADMIN_BODY_BYTES),
            invite,
        ),
        Route::delete(
            "/v1/admin/waitlist/{id}",
            v1(super::MAX_ADMIN_BODY_BYTES),
            remove,
        ),
        Route::put(
            "/v1/admin/pages/{code}/takedown",
            v1(super::MAX_ADMIN_BODY_BYTES),
            take_down,
        ),
        Route::put(
            "/v1/admin/short-links/{code}",
            v1(super::MAX_ADMIN_BODY_BYTES),
            disable_short_link,
        ),
        Route::put(
            "/v1/admin/walls/{team}/takedown",
            v1(super::MAX_ADMIN_BODY_BYTES),
            hide_wall,
        ),
        Route::put(
            "/v1/admin/teams/{id}/plan",
            v1(super::MAX_ADMIN_BODY_BYTES),
            comp_plan,
        ),
        Route::delete(
            "/v1/admin/teams/{id}/plan",
            v1(super::MAX_ADMIN_BODY_BYTES),
            end_comp_plan,
        ),
        Route::post(
            "/v1/admin/teams/{id}/credits",
            v1(super::MAX_ADMIN_BODY_BYTES),
            grant_credits,
        ),
        Route::put(
            "/v1/admin/settings/signup",
            v1(super::MAX_ADMIN_BODY_BYTES),
            save_signup_settings,
        ),
        Route::put(
            "/v1/admin/settings/apps/{provider}",
            v1(super::MAX_ADMIN_BODY_BYTES),
            save_social_app,
        ),
        Route::delete(
            "/v1/admin/settings/apps/{provider}",
            v1(super::MAX_ADMIN_BODY_BYTES),
            remove_social_app,
        ),
        Route::post(
            "/v1/admin/admins",
            v1(super::MAX_ADMIN_BODY_BYTES),
            add_admin,
        ),
        Route::delete(
            "/v1/admin/admins/{email}",
            v1(super::MAX_ADMIN_BODY_BYTES),
            remove_admin,
        ),
        Route::put(
            "/v1/admin/server-settings",
            v1(super::MAX_ADMIN_BODY_BYTES),
            save_server_settings,
        ),
        Route::delete(
            "/v1/admin/server-settings/{key}",
            v1(super::MAX_ADMIN_BODY_BYTES),
            remove_server_setting,
        ),
        Route::post(
            "/v1/admin/server-settings/email/test",
            v1(super::MAX_ADMIN_BODY_BYTES),
            send_test_mail,
        ),
        Route::post(
            "/v1/admin/server-settings/storage/test",
            v1(super::MAX_ADMIN_BODY_BYTES),
            test_storage,
        ),
        Route::put(
            "/v1/admin/teams/{id}/storage-budget",
            v1(super::MAX_ADMIN_BODY_BYTES),
            storage_budget,
        ),
    ]
}
