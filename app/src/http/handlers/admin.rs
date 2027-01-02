//! The site admin console, `/v1/admin/*`: totals, users, teams, waitlist approval, the sign-up
//! rules, the social apps (the credentials of the apps registered at each network) and the admins
//! themselves. Only for a site admin (`admins.rs`), signed in with the session cookie (API tokens
//! do not reach it: `CurrentUser` reads the cookie alone). Nothing here returns post bodies,
//! tokens or any credential: a social app's secret goes in and is never given back. The waitlist list itself is `waitlist::admin_list`.
use crate::http::extract::State;
use std::collections::BTreeMap;

use crate::database::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement};
use axum::{
    extract::{rejection::QueryRejection, FromRequestParts, Path, Query},
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use laravel::model::update;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::http::handlers::auth::{internal, signup_rules, Body, CurrentUser, FromWeb};
use crate::http::handlers::waitlist::{error, is_admin, like, Reply};
use crate::http::requests::admin::{
    CompPlan, DisableShortLink, DisableTeamShortLinks, FailedPostsQuery, HideConfigWarning,
    HideWall, InviteBody, InviteQuery, ListQuery, NewAdmin, NewAppFlag, NewCredits,
    NewServerSettings, NewSetupState, NewSignupSettings, NewSocialApp, NewStorageBudget,
    RunDiagnostics, TakeDown, TestMail,
};
use crate::http::resources::admin::{
    AccountTotals, AdminEntry, AdminList, AdminShortLink, AdminTeam, AdminTeams, AdminUser,
    AdminUsers, AppExtra, AppFlag, Approval, ConfigWarningList, CreditsGranted, Diagnostics,
    ErrorTrackingChecked, FailedPost, FailedPostTeam, FailedPosts, InvitePreview, Invited,
    Overview, PageReportRow, PageReports, Running, ServerSetting, ServerSettingGroup,
    ServerSettings, SetupState, SignupSettings, SocialApp, StorageChecked, TeamStorage,
    TestMailSent, WaitlistTotals,
};
use crate::http::resources::waitlist::{AdminSignup, Error};
use crate::services::admins::{RemoveError, Source};
use crate::services::config_warnings;
use crate::services::error_tracking;
use crate::services::provider_apps::{Input, SaveError, Status};
use crate::services::rate_limit::{daily_refund, daily_reserve};
use crate::services::settings::{self, SaveError as SettingsError};
use crate::services::setup_state as setup;
use crate::{
    config::signup_entry,
    models::{db_err, WaitlistSignup},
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

impl<S: Send + Sync> FromRequestParts<S> for Admin {
    type Rejection = Reply;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Reply> {
        let app = &crate::http::extract::app_of().await?;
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

/// An answer that shows what is saved as settings or social apps is never kept by a browser or a
/// proxy, so a masked secret is not left in a cache either.
fn no_store(mut res: Response) -> Response {
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    res
}

fn stmt(sql: &str, values: impl IntoIterator<Item = crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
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

/// The release this server runs, and, only while the update check is on, the newest one found.
pub(crate) async fn running(app: &AppState) -> Result<Running, DbErr> {
    let on = app.settings.update_check_on();
    let found = if on {
        crate::services::updates::stored(&app.db).await?
    } else {
        None
    };
    Ok(Running {
        release: app.site.release.clone(),
        commit: app.site.git_commit.clone(),
        update_check: on,
        update_available: found
            .as_ref()
            .is_some_and(|l| crate::services::updates::is_newer(&app.site.release, &l.tag)),
        latest_checked_at: found.as_ref().map(|l| l.checked_at.fixed_offset()),
        latest: found.map(|l| l.tag),
    })
}

/// Totals for the console's first page. Counts only.
#[utoipa::path(get, path = "/admin/overview", tag = "admin", security(("session" = [])),
    responses((status = 200, body = Overview), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
pub async fn overview(State(app): State<AppState>, _: Admin) -> Response {
    let found = async {
        let row = app
            .db
            .query_one_raw(stmt(OVERVIEW, []))
            .await?
            .ok_or_else(|| DbErr::RecordNotFound("overview".into()))?;
        let warnings = config_warnings::read(&app.db, &app.config_warning_items()).await?;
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
            config_warnings: visible_warnings(&warnings),
            config_warning_items: warnings.into_iter().map(Into::into).collect(),
            running: running(&app).await?,
        })
    };
    match found.await {
        Ok(overview) => Json(overview).into_response(),
        Err(e) => internal(e, "admin overview"),
    }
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
pub async fn users(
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
pub async fn teams(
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
        let default = app.settings.team_storage_bytes(app.site.team_storage_bytes);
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

const FAILED_PLATFORM_CHARS: usize = 30;

/// The team, network, limit and offset of a failed-posts query; `None` is a `422 invalid_query`.
fn failed_page(
    q: Result<Query<FailedPostsQuery>, QueryRejection>,
) -> Option<(Option<Uuid>, Option<String>, i64, i64)> {
    let Query(q) = q.ok()?;
    let platform = q
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    if platform.is_some_and(|p| {
        p.len() > FAILED_PLATFORM_CHARS || !p.bytes().all(|b| b.is_ascii_lowercase())
    }) {
        return None;
    }
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return None;
    }
    let offset = i64::try_from(q.offset.unwrap_or(0)).ok()?;
    Some((
        q.team_id,
        platform.map(str::to_owned),
        limit.cast_signed(),
        offset,
    ))
}

const FAILED_WHERE: &str = "p.status = 'failed' AND ($1::uuid IS NULL OR p.team_id = $1) \
    AND ($2::text IS NULL OR p.platform = $2)";

// Only the failed targets' accounts are joined, never the post's body, media or any token.
const FAILED_POSTS: &str =
    "SELECT p.id, p.platform, p.scheduled_at, p.updated_at AS failed_at, p.error, \
    t.id AS team_id, t.name AS team_name, \
    COALESCE((SELECT jsonb_agg(jsonb_build_object('social_account_id', x.social_account_id, \
        'provider', a.provider, 'handle', a.handle, 'display_name', a.display_name, \
        'error', x.error) ORDER BY x.created_at, x.id) \
      FROM post_targets x LEFT JOIN social_accounts a ON a.id = x.social_account_id \
      WHERE x.post_id = p.id AND x.status = 'failed'), '[]') AS accounts \
    FROM posts p JOIN teams t ON t.id = p.team_id WHERE {where} \
    ORDER BY p.updated_at DESC, p.id DESC LIMIT $3 OFFSET $4";

/// Posts that failed to publish, on every team, newest failure first, with the reason their team
/// sees. `team_id` and `platform` narrow it. Nothing from the post itself but its network, times
/// and reason; no text, media or token.
#[utoipa::path(get, path = "/admin/failed-posts", tag = "admin", security(("session" = [])),
    params(FailedPostsQuery),
    responses((status = 200, body = FailedPosts), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
pub async fn failed_posts(
    State(app): State<AppState>,
    _: Admin,
    q: Result<Query<FailedPostsQuery>, QueryRejection>,
) -> Response {
    let Some((team, platform, limit, offset)) = failed_page(q) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        let (team, platform): (crate::database::Value, crate::database::Value) =
            (team.into(), platform.into());
        let count = format!("SELECT count(*) AS n FROM posts p WHERE {FAILED_WHERE}");
        let counted = app
            .db
            .query_one_raw(stmt(&count, [team.clone(), platform.clone()]))
            .await?;
        let total = counted.map_or(Ok(0), |r| r.try_get("", "n"))?;
        let values = [team, platform, limit.into(), offset.into()];
        let sql = FAILED_POSTS.replace("{where}", FAILED_WHERE);
        let rows = app.db.query_all_raw(stmt(&sql, values)).await?;
        let posts = rows
            .iter()
            .map(|r| {
                let accounts: serde_json::Value = r.try_get("", "accounts")?;
                Ok(FailedPost {
                    id: r.try_get("", "id")?,
                    team: FailedPostTeam {
                        id: r.try_get("", "team_id")?,
                        name: r.try_get("", "team_name")?,
                    },
                    platform: r.try_get("", "platform")?,
                    scheduled_at: r.try_get("", "scheduled_at")?,
                    failed_at: r.try_get("", "failed_at")?,
                    error: r.try_get("", "error")?,
                    accounts: serde_json::from_value(accounts)
                        .map_err(|e| DbErr::Custom(format!("accounts: {e}")))?,
                })
            })
            .collect::<Result<_, DbErr>>()?;
        Ok::<_, DbErr>(FailedPosts { total, posts })
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "admin failed posts"),
    }
}

/// The invite mail: how to start, with a link to `{WEB_URL}/signup`. The step about plans is there
/// only while billing is on: with it off there is no plan to pick.
async fn send_invite(app: &AppState, email: &str) -> Result<(), String> {
    let steps = if app.billing.on() {
        "2. On the Plans page, pick a plan. A first plan starts with a 7-day free trial.\n\
         3. Connect a social account, then write a post and publish or schedule it."
    } else {
        "2. Connect a social account, then write a post and publish or schedule it."
    };
    let text = format!(
        "Good news: you are off the SocialReins waitlist and can now create your account.\n\n\
         How to start:\n\
         1. Open the link below and sign in with this email address. We email you a link, no password.\n\
         {steps}\n\n\
         Create my account:\n\n{}/signup\n\n\
         If you did not join the waitlist, ignore this email.\n",
        app.site.web_url
    );
    crate::mail::send(email, INVITE_SUBJECT, text, &app.site.web_url).await
}

/// Whether a failed `send_invite` may have reached the person all the same: the provider did not
/// answer in time, so it may have sent the mail. Any other failure is a refusal, and nothing went
/// out.
fn may_have_gone_out(error: &str) -> bool {
    error.ends_with("timeout")
}

/// The signup as it is now (`row` when it cannot be read again), to name in an answer with the
/// approval it kept.
async fn reread(row: WaitlistSignup) -> WaitlistSignup {
    match WaitlistSignup::find(row.id).await {
        Ok(Some(now)) => now,
        _ => row,
    }
}

/// Records that the invite mail went out now, and returns the signup as it is then (`fallback`
/// when it cannot be read again). A lost update is logged: the mail went out all the same, and
/// the page then offers a resend.
async fn mark_sent(id: Uuid, fallback: WaitlistSignup) -> WaitlistSignup {
    let done = async {
        update!(WaitlistSignup::query().filter(WaitlistSignup::id.eq(id)) {
            invite_sent_at: laravel::now().timestamp(),
            invite_unsure_at: None::<Timestamp>,
        })
        .await
        .map_err(db_err)?;
        WaitlistSignup::find(id).await.map_err(db_err)
    };
    match done.await {
        Ok(Some(row)) => row,
        Ok(None) => fallback,
        Err(e) => {
            tracing::error!(error = %e, "waitlist invite time not saved");
            fallback
        }
    }
}

/// Records that the invite mail may have gone out although nobody could confirm it, and returns
/// the signup as it is then (`fallback` when it cannot be read again). A lost update is logged:
/// the page then offers a resend without the warning.
async fn mark_unsure(id: Uuid, fallback: WaitlistSignup) -> WaitlistSignup {
    let done = async {
        update!(WaitlistSignup::query().filter(WaitlistSignup::id.eq(id)) {
            invite_unsure_at: laravel::now().timestamp(),
        })
        .await
        .map_err(db_err)?;
        WaitlistSignup::find(id).await.map_err(db_err)
    };
    match done.await {
        Ok(Some(row)) => row,
        Ok(None) => fallback,
        Err(e) => {
            tracing::error!(error = %e, "waitlist invite unsure time not saved");
            fallback
        }
    }
}

/// Approves a waitlist signup and sends the invite ("Approve and send invite"): its exact email
/// may then sign up whatever the sign-up rules say, and is told so by email (`send_invite`).
/// `invite_sent_at` is set only when the mail went out; if it did not, the approval stands and
/// `resend_invite` sends it again. `invite_unsure_at` is set when the mail may have gone out and
/// is cleared when a later mail goes out. `mail` says which: `failed` when the provider refused
/// the mail, `unsure` when it did not answer in time and the mail may have gone out. Approving
/// again changes nothing and sends nothing.
#[utoipa::path(post, path = "/admin/waitlist/{id}/approve", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)),
    responses((status = 200, body = Approval), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 500, body = Error)))]
pub async fn approve(
    _: FromWeb,
    State(app): State<AppState>,
    _: Admin,
    Path(id): Path<Uuid>,
) -> Response {
    let found = async {
        // One UPDATE claims the approval, so two calls at once send one email.
        let claimed = update!(WaitlistSignup::query()
            .filter(WaitlistSignup::id.eq(id))
            .filter(WaitlistSignup::approved_at.is_null()) {
            approved_at: laravel::now().timestamp(),
        })
        .await
        .map_err(db_err)?;
        let row = WaitlistSignup::find(id).await.map_err(db_err)?;
        Ok::<_, DbErr>((claimed == 1, row))
    };
    let (new, row) = match found.await {
        Ok((new, Some(row))) => (new, row),
        Ok((_, None)) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "waitlist approve"),
    };
    let (mail, row) = if new {
        match send_invite(&app, &row.email).await {
            Ok(()) => ("sent", mark_sent(id, row).await),
            // The provider may have taken the mail before the timeout: the approval stands and
            // the answer says so, so the admin checks before a resend.
            Err(e) if may_have_gone_out(&e) => {
                tracing::warn!(error = %e, "waitlist approval mail unconfirmed");
                ("unsure", mark_unsure(id, row).await)
            }
            Err(e) => {
                tracing::error!(error = %e, "waitlist approval mail not sent");
                ("failed", row)
            }
        }
    } else {
        ("already_approved", row)
    };
    Json(Approval {
        signup: row.into(),
        mail: mail.into(),
    })
    .into_response()
}

/// Sends the invite mail to an approved signup again, whether or not it went out before
/// ("Resend invite"): `invite_sent_at` becomes now when the mail goes out (clearing
/// `invite_unsure_at`) and stays as it was when it does not (setting `invite_unsure_at` on a
/// timeout). `404 not_found` for no such signup, `422 not_approved` for one that has not been
/// approved, `429 rate_limited` past the invite mails a day the batch shares. A mail the provider
/// refuses (`mail: failed`) is given back to that count; one it did not answer in time
/// (`mail: unsure`, it may have gone out) keeps its hit.
#[utoipa::path(post, path = "/admin/waitlist/{id}/resend-invite", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)),
    responses((status = 200, body = Approval), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 500, body = Error)))]
pub async fn resend_invite(
    _: FromWeb,
    State(app): State<AppState>,
    _: Admin,
    Path(id): Path<Uuid>,
) -> Response {
    let row = match WaitlistSignup::find(id).await {
        Ok(Some(row)) => row,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "waitlist resend"),
    };
    if row.approved_at.is_none() {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_approved");
    }
    let caps = [(INVITE_BUCKET.to_owned(), INVITES_PER_DAY)];
    let reserved = match daily_reserve(&app.db, &caps).await {
        Ok(Some(ids)) => ids,
        Ok(None) => return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        Err(e) => return internal(e, "waitlist resend cap check"),
    };
    // A task of its own, so a browser that gives up waiting cannot stop the send between the
    // mail and the time it is recorded.
    let sending = crate::mail::Sending::begin();
    let task = crate::http::task::spawn(async move {
        let _sending = sending;
        match send_invite(&app, &row.email).await {
            Ok(()) => ("sent", mark_sent(id, row).await),
            // A timeout may have gone through: its hit stays, as in a batch, and the answer says
            // `unsure` so the admin checks before pressing it again.
            Err(e) if may_have_gone_out(&e) => {
                tracing::warn!(error = %e, "waitlist invite resend unconfirmed");
                ("unsure", mark_unsure(id, row).await)
            }
            Err(e) => {
                tracing::error!(error = %e, "waitlist invite resend not sent");
                daily_refund(&app.db, &reserved).await;
                ("failed", row)
            }
        }
    });
    match task.await {
        Ok((mail, row)) => Json(Approval {
            signup: row.into(),
            mail: mail.into(),
        })
        .into_response(),
        Err(e) => internal(e, "waitlist resend task"),
    }
}

/// Verified signups an admin has not approved yet.
fn not_invited() -> laravel::db::Builder<WaitlistSignup> {
    WaitlistSignup::query()
        .filter(WaitlistSignup::verified_at.is_not_null())
        .filter(WaitlistSignup::approved_at.is_null())
}

/// Who a batch of `count` invites would reach: the oldest verified signups not yet invited.
/// Changes nothing.
#[utoipa::path(get, path = "/admin/waitlist-invites", tag = "admin", security(("session" = [])),
    params(InviteQuery),
    responses((status = 200, body = InvitePreview), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
pub async fn invite_preview(
    State(app): State<AppState>,
    _: Admin,
    q: Result<Query<InviteQuery>, QueryRejection>,
) -> Response {
    let count = match q {
        Ok(Query(InviteQuery { count: Some(n) })) if (1..=MAX_INVITE_BATCH as u64).contains(&n) => {
            n
        }
        _ => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_count"),
    };
    let found = async {
        let eligible = not_invited().count().await.map_err(db_err)?;
        let selected = not_invited()
            .order_by(WaitlistSignup::created_at.asc())
            .order_by(WaitlistSignup::id.asc())
            .limit(count)
            .get()
            .await
            .map_err(db_err)?;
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

/// Invites the listed verified signups, oldest first: each is approved (it may sign up whatever
/// the sign-up rules say) and gets the invite mail. Nobody is mailed twice: one UPDATE claims
/// each approval, so a repeated or concurrent call skips the ones already invited. At most 100
/// invite mails per rolling 24 hours (`capped` beyond that). A mail that fails behaves as in a
/// single approve: the approval stands with `invite_sent_at` empty, the signup is named in
/// `failed_signups` (the provider refused it) or `unsure_signups` (no answer in time, it may have
/// gone out, `invite_unsure_at` set), and `resend_invite` sends it again. Needs a sign-in from
/// the last 10 minutes (else
/// `403 reauth_required`); `422 invalid_ids` for no ids or more than 50.
#[utoipa::path(post, path = "/admin/waitlist-invites", tag = "admin", security(("session" = [])),
    request_body = InviteBody,
    responses((status = 200, body = Invited), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 413, body = Error),
        (status = 415, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
pub async fn invite(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<InviteBody>,
) -> Response {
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
        .filter(WaitlistSignup::id.is_in(ids.clone()))
        .order_by(WaitlistSignup::created_at.asc())
        .order_by(WaitlistSignup::id.asc())
        .get()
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
        failed_signups: Vec::new(),
        unsure_signups: Vec::new(),
    };
    // A task of its own, so a browser that gives up waiting cannot stop the batch between a
    // claim and its mail.
    let sending = crate::mail::Sending::begin();
    let task = crate::http::task::spawn(async move {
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
            let claimed = update!(WaitlistSignup::query()
                .filter(WaitlistSignup::id.eq(row.id))
                .filter(WaitlistSignup::approved_at.is_null())
                .filter(WaitlistSignup::verified_at.is_not_null()) {
                approved_at: laravel::now().timestamp(),
            })
            .await;
            match claimed {
                Ok(1) => {}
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
                Ok(()) => {
                    mark_sent(row.id, row).await;
                    done.sent += 1;
                }
                // The provider may have taken the mail before the timeout: keep the approval and
                // the cap hit rather than risk a second mail. `invite_sent_at` stays empty, so
                // the page offers a resend, and the answer names the signup.
                Err(e) if may_have_gone_out(&e) => {
                    tracing::warn!(error = %e, "waitlist invite mail unconfirmed");
                    done.unsure += 1;
                    done.unsure_signups
                        .push(mark_unsure(row.id, row).await.into());
                }
                // Refused, so nothing went out: its cap hit is given back and the approval
                // stands, as after a single approve. The answer names the signup, and the page
                // offers Resend invite on its row.
                Err(e) => {
                    tracing::error!(error = %e, "waitlist invite mail not sent");
                    daily_refund(&app.db, &reserved).await;
                    done.failed += 1;
                    done.failed_signups.push(reread(row).await.into());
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
pub async fn remove(_: FromWeb, _: Admin, Path(id): Path<Uuid>) -> Response {
    let deleted = WaitlistSignup::query()
        .filter(WaitlistSignup::id.eq(id))
        .delete()
        .await;
    match deleted {
        Ok(1) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "waitlist delete"),
    }
}

const PAGE_REPORTS: &str = "SELECT r.id, r.kind, \
    CASE WHEN r.kind = 'wall' THEN coalesce(t.slug, t.code) ELSE coalesce(b.handle, r.target) END \
        AS target, \
    r.team_id, t.name AS team, r.reason, r.message, r.contact, r.created_at, \
    CASE WHEN r.kind = 'wall' THEN t.wall_hidden \
        ELSE coalesce(p.taken_down_at, b.taken_down_at) IS NOT NULL END AS taken_down, \
    (SELECT count(*) FROM page_reports x WHERE x.kind = r.kind AND \
        CASE r.kind WHEN 'wall' THEN x.team_id = r.team_id WHEN 'page' THEN x.page_id = r.page_id \
        ELSE coalesce(x.bio_id = r.bio_id, x.target = r.target AND x.team_id = r.team_id) END) \
        AS reports \
    FROM page_reports r JOIN teams t ON t.id = r.team_id \
    LEFT JOIN post_pages p ON p.id = r.page_id LEFT JOIN bio_pages b ON b.id = r.bio_id \
    ORDER BY r.created_at DESC, r.id DESC LIMIT 200";

/// The latest 200 reports of public pages, walls and link in bio pages ("Report this page",
/// "Report this wall"), newest first.
#[utoipa::path(get, path = "/admin/page-reports", tag = "admin", security(("session" = [])),
    responses((status = 200, body = PageReports), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
pub async fn page_reports(State(app): State<AppState>, _: Admin) -> Response {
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

/// Takes the public page with `code` down, or gives it back: the public route answers `404`
/// whatever the team's own switch says, and the team cannot undo it. `204`; `404` for an unknown
/// code.
#[utoipa::path(put, path = "/admin/pages/{code}/takedown", tag = "admin",
    security(("session" = [])), params(("code" = String, Path,)), request_body = TakeDown,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
pub async fn take_down(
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

const SHORT_LINK: &str =
    "SELECT l.code, l.url, l.platform, l.disabled_at IS NOT NULL AS disabled, \
    COALESCE(t.slug, t.code) AS team, t.id AS team_id, \
    t.short_links_off_at IS NOT NULL AS team_disabled, \
    COALESCE((SELECT sum(c.clicks) FROM short_link_clicks c WHERE c.link_id = l.id), 0)::bigint \
      AS clicks \
    FROM short_links l JOIN teams t ON t.id = l.team_id WHERE l.code = $1";

async fn read_short_link(app: &AppState, code: &str) -> Result<Option<AdminShortLink>, DbErr> {
    let row = app
        .db
        .query_one_raw(stmt(SHORT_LINK, [code.into()]))
        .await?;
    row.map(|row| {
        Ok(AdminShortLink {
            code: row.try_get("", "code")?,
            url: row.try_get("", "url")?,
            disabled: row.try_get("", "disabled")?,
            team: row.try_get("", "team")?,
            team_id: row.try_get("", "team_id")?,
            team_disabled: row.try_get("", "team_disabled")?,
            platform: row.try_get("", "platform")?,
            clicks: row.try_get("", "clicks")?,
        })
    })
    .transpose()
}

/// The short link `code`: where it goes, whose it is and what is switched off. Looking counts no
/// click. `404` for an unknown code.
#[utoipa::path(get, path = "/admin/short-links/{code}", tag = "admin",
    security(("session" = [])), params(("code" = String, Path,)),
    responses((status = 200, body = AdminShortLink), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error),
        (status = 500, body = Error)))]
pub async fn short_link(
    State(app): State<AppState>,
    _: Admin,
    Path(code): Path<String>,
) -> Response {
    match read_short_link(&app, &code).await {
        Ok(Some(link)) => Json(link).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "admin short link"),
    }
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
pub async fn disable_short_link(
    _: FromWeb,
    State(app): State<AppState>,
    current: Admin,
    Path(code): Path<String>,
    Body(body): Body<DisableShortLink>,
) -> Response {
    let sql = "UPDATE short_links \
               SET disabled_at = CASE WHEN $2 THEN COALESCE(disabled_at, now()) END \
               WHERE code = $1";
    let done = async {
        app.db
            .execute_raw(stmt(sql, [code.clone().into(), body.disabled.into()]))
            .await?;
        read_short_link(&app, &code).await
    };
    match done.await {
        Ok(Some(link)) => {
            tracing::info!(
                admin = %current.0.0.email,
                code = %link.code,
                team = %link.team,
                disabled = body.disabled,
                "short link switch"
            );
            Json(link).into_response()
        }
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "short link disable"),
    }
}

/// Switches all short links of a team off, or back on, for a team that sends people to phishing
/// pages: the links it has and the ones it makes while this is on answer `410 gone` and count
/// nothing, and the team cannot undo it. Giving them back leaves a link that was switched off by
/// itself off. `204`; `404` for an unknown team.
#[utoipa::path(put, path = "/admin/teams/{id}/short-links", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)),
    request_body = DisableTeamShortLinks,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
pub async fn disable_team_short_links(
    _: FromWeb,
    State(app): State<AppState>,
    current: Admin,
    Path(id): Path<Uuid>,
    Body(body): Body<DisableTeamShortLinks>,
) -> Response {
    let sql = "UPDATE teams SET \
               short_links_off_at = CASE WHEN $2 THEN COALESCE(short_links_off_at, now()) END \
               WHERE id = $1";
    let done = app
        .db
        .execute_raw(stmt(sql, [id.into(), body.disabled.into()]))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => {
            tracing::info!(
                admin = %current.0.0.email,
                team = %id,
                disabled = body.disabled,
                "team short links switch"
            );
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "team short links disable"),
    }
}

/// Takes the public wall of `team` (slug or code) down, or gives it back: the public route
/// answers `404` while it is down, and the team cannot undo it. `204`; `404` for an unknown team.
#[utoipa::path(put, path = "/admin/walls/{team}/takedown", tag = "admin",
    security(("session" = [])), params(("team" = String, Path,)), request_body = HideWall,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
pub async fn hide_wall(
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

/// Takes the link in bio page with `handle` down, or gives it back: the public page and its buttons
/// answer `404` whatever the team's own switch says, and the team cannot undo it, rename its way
/// out or delete the page. `204`; `404` for an unknown handle.
#[utoipa::path(put, path = "/admin/bio/{handle}/takedown", tag = "admin",
    security(("session" = [])), params(("handle" = String, Path,)), request_body = TakeDown,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 500, body = Error)))]
pub async fn take_down_bio(
    _: FromWeb,
    State(app): State<AppState>,
    current: Admin,
    Path(handle): Path<String>,
    Body(body): Body<TakeDown>,
) -> Response {
    let handle = handle.trim().to_ascii_lowercase();
    let sql = "UPDATE bio_pages SET taken_down_at = CASE WHEN $2 THEN COALESCE(taken_down_at, now()) END \
               WHERE handle = $1";
    let done = app
        .db
        .execute_raw(stmt(sql, [handle.clone().into(), body.taken_down.into()]))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => {
            tracing::info!(
                admin = %current.0.0.email,
                handle = %handle,
                taken_down = body.taken_down,
                "link in bio take-down"
            );
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "bio takedown"),
    }
}

/// Gives a team a comped plan: free, no Stripe, no end (`provider = 'comp'`, `active`). For the
/// early teams billing must not lock out. Never over a live paid (Stripe) plan: `409
/// has_paid_plan`. `422 invalid_plan`, `404` for an unknown team. Recent sign-in.
#[utoipa::path(put, path = "/admin/teams/{id}/plan", tag = "admin",
    security(("session" = [])), params(("id" = Uuid, Path,)), request_body = CompPlan,
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 409, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
pub async fn comp_plan(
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
pub async fn end_comp_plan(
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
pub async fn grant_credits(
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
        "x" => crate::modules::billing::Kind::X,
        "ai" => crate::modules::billing::Kind::Ai,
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
        crate::modules::billing::grant(&app.db, id, kind, body.amount, "admin grant", None).await?;
        crate::modules::billing::balance(&app.db, id, kind).await
    };
    match granted.await {
        Ok(balance) => (StatusCode::CREATED, Json(CreditsGranted { balance })).into_response(),
        Err(e) => internal(e, "credit grant"),
    }
}

/// The text of every warning an admin has not hidden: the lines the overview's older field carries.
fn visible_warnings(items: &[config_warnings::Item]) -> Vec<String> {
    items
        .iter()
        .filter(|i| !i.hidden)
        .map(|i| i.text.clone())
        .collect()
}

/// Hides one boot warning as it reads now (`{"hidden": true}`), or shows it again
/// (`{"hidden": false}`), for every admin. A hidden warning shows again when its text changes.
/// `404 not_found` when no current warning has that id (it may be gone since the page loaded).
#[utoipa::path(put, path = "/admin/config-warnings/{id}", tag = "admin", security(("session" = [])),
    params(("id" = String, Path, description = "A warning's id, from the overview's config_warning_items")),
    request_body = HideConfigWarning,
    responses((status = 200, body = ConfigWarningList), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
pub async fn hide_config_warning(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(id): Path<String>,
    Body(body): Body<HideConfigWarning>,
) -> Response {
    let saved = config_warnings::set_hidden(
        &app.db,
        current.0.id,
        &app.config_warning_items(),
        &id,
        body.hidden,
    )
    .await;
    no_store(match saved {
        Ok(Some(items)) => Json(ConfigWarningList {
            config_warnings: visible_warnings(&items),
            config_warning_items: items.into_iter().map(Into::into).collect(),
        })
        .into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "config warning hide"),
    })
}

/// The steps of the setup checklist an admin skipped, shared by every admin and browser.
#[utoipa::path(get, path = "/admin/setup", tag = "admin", security(("session" = [])),
    responses((status = 200, body = SetupState), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
pub async fn setup_state(State(app): State<AppState>, _: Admin) -> Response {
    no_store(match setup::skipped(&app.db).await {
        Ok(skipped) => Json(SetupState { skipped }).into_response(),
        Err(e) => internal(e, "setup state"),
    })
}

/// Saves which checklist steps are skipped: the list replaces the saved one. `422 invalid_skipped`
/// for an id that is not a step id or more than 30 steps.
#[utoipa::path(put, path = "/admin/setup", tag = "admin", security(("session" = [])),
    request_body = NewSetupState,
    responses((status = 200, body = SetupState), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 413, body = Error),
        (status = 415, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
pub async fn save_setup_state(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<NewSetupState>,
) -> Response {
    let Some(skipped) = setup::clean(&body.skipped) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_skipped");
    };
    no_store(match setup::save(&app.db, current.0.id, &skipped).await {
        Ok(()) => Json(SetupState { skipped }).into_response(),
        Err(e) => internal(e, "setup state save"),
    })
}

/// The sign-up rules in force.
#[utoipa::path(get, path = "/admin/settings/signup", tag = "admin", security(("session" = [])),
    responses((status = 200, body = SignupSettings), (status = 401, body = Error),
        (status = 403, body = Error), (status = 500, body = Error)))]
pub async fn signup_settings(State(app): State<AppState>, _: Admin) -> Response {
    match signup_rules(&app).await {
        Ok(rules) => Json(SignupSettings {
            mode: rules.mode,
            domains: rules.domains,
            source: if rules.saved { "saved" } else { "env" }.into(),
            env_set: app.site.signup_env_set,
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
pub async fn save_signup_settings(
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
            env_set: app.site.signup_env_set,
        })
        .into_response(),
        Err(e) => internal(e, "signup settings save"),
    }
}

fn social_app(app: &AppState, s: Status) -> SocialApp {
    let uris: Vec<String> = s
        .network
        .callbacks
        .iter()
        .map(|c| format!("{}{c}", app.site.brain_url))
        .collect();
    SocialApp {
        provider: s.network.key.into(),
        name: s.network.name.into(),
        configured: s.source != crate::services::provider_apps::Source::None,
        source: s.source.as_str().into(),
        has_secret: s.source != crate::services::provider_apps::Source::None,
        secret_masked: s.secret_masked,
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
            .map(|e| AppExtra {
                name: e.name.into(),
                label: e.label.into(),
                set: s.extra_set,
                masked: s.extra_masked.clone(),
                required: e.required,
                in_use: s.extra_in_use,
                help: e.help.into(),
            })
            .collect(),
        webhook_uris: s
            .network
            .webhooks
            .iter()
            .map(|w| format!("{}{w}", app.site.brain_url))
            .collect(),
        scopes: s.network.scopes.iter().map(|&x| x.into()).collect(),
        notes: s.network.notes.iter().map(|&x| x.into()).collect(),
        flag: s
            .network
            .flag
            .as_ref()
            .zip(s.flag.as_ref())
            .map(|(d, f)| AppFlag {
                label: d.label.into(),
                help: d.help.into(),
                on: f.on,
                source: f.source.as_str().into(),
            }),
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
pub async fn social_apps(State(app): State<AppState>, _: Admin) -> Response {
    no_store(match app.connectors.provider_apps.statuses(&app.db).await {
        Ok(list) => Json(
            list.into_iter()
                .map(|s| social_app(&app, s))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => internal(e, "social apps"),
    })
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
pub async fn save_social_app(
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
    no_store(
        match app
            .connectors
            .provider_apps
            .save(&app.db, &provider, current.0.id, input)
            .await
        {
            Ok(status) => {
                tracing::info!(admin = %current.0.email, provider, "social app saved");
                Json(social_app(&app, status)).into_response()
            }
            Err(e) => social_app_error(e, "social app save"),
        },
    )
}

/// Ticks or unticks the approval of one network (Meta's Human Agent, LinkedIn's Community
/// Management API). It replaces the server's setting and applies at once. Needs a sign-in from the
/// last 10 minutes. `404` for a network that has no such tick.
#[utoipa::path(put, path = "/admin/settings/apps/{provider}/flag", tag = "admin",
    security(("session" = [])), params(("provider" = String, Path,)), request_body = NewAppFlag,
    responses((status = 200, body = SocialApp), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 500, body = Error)))]
pub async fn save_social_app_flag(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(provider): Path<String>,
    Body(body): Body<NewAppFlag>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    no_store(
        match app
            .connectors
            .provider_apps
            .save_flag(&app.db, &provider, current.0.id, body.enabled)
            .await
        {
            Ok(status) => {
                tracing::info!(admin = %current.0.email, provider, enabled = body.enabled, "social app tick saved");
                Json(social_app(&app, status)).into_response()
            }
            Err(e) => social_app_error(e, "social app tick"),
        },
    )
}

/// Removes the app saved for one network: the server's settings apply again (`source` `env`), or
/// the network is off (`none`). `200` with the app as it stands, also when nothing was saved.
/// Needs a sign-in from the last 10 minutes.
#[utoipa::path(delete, path = "/admin/settings/apps/{provider}", tag = "admin",
    security(("session" = [])), params(("provider" = String, Path,)),
    responses((status = 200, body = SocialApp), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 500, body = Error)))]
pub async fn remove_social_app(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(provider): Path<String>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    no_store(
        match app
            .connectors
            .provider_apps
            .remove(&app.db, &provider)
            .await
        {
            Ok(status) => {
                tracing::info!(admin = %current.0.email, provider, "social app removed");
                Json(social_app(&app, status)).into_response()
            }
            Err(e) => social_app_error(e, "social app remove"),
        },
    )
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
pub async fn admins(State(app): State<AppState>, _: Admin) -> Response {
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
pub async fn add_admin(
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
pub async fn remove_admin(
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
                    Some(app.settings.mail_sends())
                } else {
                    match g.key {
                        "ai" => Some(app.ai.key().is_some()),
                        "billing" => Some(app.billing.on() && app.billing.stripe().configured()),
                        "site" => Some(app.site.turnstile.is_some()),
                        "monitoring" => Some(app.settings.error_tracking().is_some()),
                        "server" => Some(
                            app.settings
                                .legal_warning(
                                    app.settings.terms_required(app.site.terms_required),
                                    app.site.hosted(),
                                )
                                .is_none(),
                        ),
                        "google_drive" => Some(crate::services::team_drive::offered(app)),
                        _ => None,
                    }
                },
                provider: if email {
                    Some(app.settings.mail_provider().to_owned())
                } else if g.key == "monitoring" {
                    app.settings
                        .error_tracking()
                        .and_then(|(dsn, _)| error_tracking::host_of(&dsn))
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
                        default: s.default,
                        fallback: s.fallback,
                        value: s.value,
                        masked: s.masked,
                        locked: s.locked,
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
pub async fn server_settings_list(State(app): State<AppState>, _: Admin) -> Response {
    no_store(Json(server_settings(&app)).into_response())
}

/// Saves settings together, all or none, and applies them at once with no restart (other replicas
/// follow within a minute). Needs a sign-in from the last 10 minutes (else `403 reauth_required`).
/// `404` for a key that is not a setting; `422`: `invalid_value`, `mail_from_required` (a mail
/// provider needs the address it sends from), `billing_incomplete` (billing on without the
/// Stripe key, webhook secret and prices teams need to pay).
#[utoipa::path(put, path = "/admin/server-settings", tag = "admin", security(("session" = [])),
    request_body = NewServerSettings,
    responses((status = 200, body = ServerSettings), (status = 400, body = Error),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
pub async fn save_server_settings(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Body(body): Body<NewServerSettings>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let keys: Vec<String> = body.values.keys().cloned().collect();
    no_store(
        match app.settings.save(&app.db, current.0.id, body.values).await {
            Ok(()) => {
                tracing::info!(admin = %current.0.email, ?keys, "server settings saved");
                Json(server_settings(&app)).into_response()
            }
            Err(e) => settings_error(e, "server settings save"),
        },
    )
}

/// Takes a saved setting away: the environment's value applies again. `200` also when nothing was
/// saved; `404` for a key that is not a setting; `422 mail_from_required` when it would leave a
/// mail provider without its address. Needs a sign-in from the last 10 minutes.
#[utoipa::path(delete, path = "/admin/server-settings/{key}", tag = "admin",
    security(("session" = [])), params(("key" = String, Path,)),
    responses((status = 200, body = ServerSettings), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 500, body = Error)))]
pub async fn remove_server_setting(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
    Path(key): Path<String>,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    no_store(match app.settings.remove(&app.db, &key).await {
        Ok(()) => {
            tracing::info!(admin = %current.0.email, key, "server setting removed");
            Json(server_settings(&app)).into_response()
        }
        Err(e) => settings_error(e, "server setting remove"),
    })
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
pub async fn send_test_mail(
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
    if !app.settings.mail_sends() {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "mail_not_configured");
    }
    let text = "This is a test email from your SocialReins server. If you can read it, mail works."
        .to_owned();
    match crate::mail::send(&to, "SocialReins test email", text, &app.site.web_url).await {
        Ok(()) => Json(TestMailSent { ok: true }).into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "test mail not sent");
            reply(StatusCode::BAD_GATEWAY, "mail_failed")
        }
    }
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
pub async fn test_storage(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
) -> Response {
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
    match crate::services::media::probe_store(store.as_ref()).await {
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

/// Sends one marked test error to the Sentry address in force (saved here, else the server's own) and
/// says whether Sentry accepted it, so an admin can see error tracking works. It goes straight to
/// Sentry rather than through the running client: `running` says whether the server already reports
/// to that address (a saved change waits for a restart). `422 error_tracking_off` with no address,
/// `502 sentry_failed` when Sentry refused it or could not be reached. Needs a sign-in from the
/// last 10 minutes.
#[utoipa::path(post, path = "/admin/server-settings/monitoring/test", tag = "admin",
    security(("session" = [])),
    responses((status = 200, body = ErrorTrackingChecked), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 502, body = Error),
        (status = 500, body = Error)))]
pub async fn test_error_tracking(
    _: FromWeb,
    State(app): State<AppState>,
    Admin(current): Admin,
) -> Response {
    if !current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let Some((dsn, _)) = app.settings.error_tracking() else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "error_tracking_off");
    };
    let Ok(http) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    else {
        return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal");
    };
    match error_tracking::send_test_event(&dsn, &http).await {
        Ok(sent) => Json(ErrorTrackingChecked {
            ok: true,
            host: sent.host,
            event_id: sent.event_id,
            running: error_tracking::running().as_deref() == Some(dsn.as_str()),
        })
        .into_response(),
        Err(failed) => {
            tracing::warn!(?failed, "error tracking test failed");
            reply(StatusCode::BAD_GATEWAY, "sentry_failed")
        }
    }
}

/// "Check my setup": runs every check now (the database, the scheduler's loops, mail, storage, the
/// public addresses, a signed call to the server's own public address, the clock, the version,
/// settings waiting for a restart, the newest backup) and answers a list of `{id, label, status,
/// detail, fix, fix_link}`, with `status` `ok`, `warn`, `fail` or `skipped`. The checks run in
/// parallel, each with a time limit (the slowest is 10 seconds), and a check that fails or hangs
/// is one failed line, never an error for the whole report. Nothing in it is a secret or an
/// environment value. `origin` is the address the browser used, to compare with `WEB_URL`.
///
/// It does not need a sign-in from the last 10 minutes and does not check the web app's
/// `Origin` (`FromWeb`): it changes nothing (it writes and deletes one small test file), a page
/// opened at a wrong address is the very case it reports, and a cross-site form cannot send the
/// JSON it needs.
#[utoipa::path(post, path = "/admin/diagnostics", tag = "admin", security(("session" = [])),
    request_body = RunDiagnostics,
    responses((status = 200, body = Diagnostics), (status = 400, body = Error), (status = 401, body = Error),
        (status = 403, body = Error), (status = 413, body = Error), (status = 415, body = Error),
        (status = 422, body = Error), (status = 500, body = Error)))]
pub async fn diagnostics(
    State(app): State<AppState>,
    _: Admin,
    Body(body): Body<RunDiagnostics>,
) -> Response {
    // A database that is down must not stop the rest of the report: say what is known.
    let running = running(&app).await.unwrap_or_else(|_| Running {
        release: app.site.release.clone(),
        commit: app.site.git_commit.clone(),
        update_check: app.settings.update_check_on(),
        latest: None,
        latest_checked_at: None,
        update_available: false,
    });
    let origin = body.origin.as_deref().filter(|o| o.len() <= 300);
    no_store(Json(crate::services::diagnostics::run(&app, origin, running).await).into_response())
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
pub async fn storage_budget(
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
                [
                    id.into(),
                    app.settings
                        .team_storage_bytes(app.site.team_storage_bytes)
                        .into(),
                ],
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

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    overview,
    users,
    teams,
    failed_posts,
    invite_preview,
    page_reports,
    signup_settings,
    social_apps,
    admins,
    server_settings_list,
    approve,
    resend_invite,
    invite,
    remove,
    take_down,
    short_link,
    disable_short_link,
    disable_team_short_links,
    hide_wall,
    take_down_bio,
    comp_plan,
    end_comp_plan,
    grant_credits,
    save_signup_settings,
    setup_state,
    save_setup_state,
    hide_config_warning,
    save_social_app,
    save_social_app_flag,
    remove_social_app,
    add_admin,
    remove_admin,
    save_server_settings,
    remove_server_setting,
    send_test_mail,
    test_storage,
    test_error_tracking,
    diagnostics,
    storage_budget
))]
pub struct Doc;
