//! Signs an app-store reviewer into a fixed demo account without email: by link
//! (`GET /review-login/{token}`, on while `REVIEW_LOGIN_TOKEN` is set) or, for a reviewer who must
//! be given a login, by address and password (`POST /auth/review-login`, on while
//! `REVIEW_LOGIN_PASSWORD` is set). Unset is the same bare 404. The demo user is never an admin,
//! and it signs in even when `REGISTRATION_DISABLED` is on, because the operator configured it.
use crate::http::extract::State;
use axum::{
    extract::Path,
    http::{header, StatusCode},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use serde_json::json;
use socialreins_core::token;

use crate::http::handlers::auth::{find_user, internal, start_session, Body, FromWeb};
use crate::http::handlers::waitlist::error;
use crate::http::requests::auth::ReviewLogin;
use crate::services::rate_limit::ClientIp;
use crate::{models::User, state::AppState};
use laravel::db;

const DEMO_EMAIL: &str = "review@socialreins.com";
const DEMO_NAME: &str = "App Review Demo";

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found").into_response()
}

pub async fn review_login(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(secret): Path<String>,
) -> Response {
    let Some(want) = &app.site.review_login_token else {
        return not_found();
    };
    if !app.limiters.login.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
    }
    // Hashing first makes the compared strings the same length whatever was sent.
    if !token::same(&token::hash(&secret), &token::hash(want)) {
        return not_found();
    }
    match sign_in(&app).await {
        Ok(Some(cookie)) => (
            [
                (header::SET_COOKIE, cookie),
                (header::CACHE_CONTROL, "no-store".into()),
            ],
            Redirect::to(&format!("{}/app", app.site.web_url)),
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "review sign-in"),
    }
}

/// `POST /auth/review-login`: the demo account's address and `REVIEW_LOGIN_PASSWORD`. A wrong
/// address and a wrong password answer the same.
pub async fn review_password(
    _: FromWeb,
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Body(body): Body<ReviewLogin>,
) -> Response {
    let Some(want) = &app.site.review_login_password else {
        return not_found();
    };
    if !app.limiters.login.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
    }
    // Both are looked at whatever the address, and hashing makes the lengths the same.
    let password = token::same(&token::hash(&body.password), &token::hash(want));
    let address = body.email.trim().eq_ignore_ascii_case(DEMO_EMAIL);
    if !(password && address) {
        return error(StatusCode::UNAUTHORIZED, "invalid_credentials").into_response();
    }
    match sign_in(&app).await {
        Ok(Some(cookie)) => (
            [
                (header::SET_COOKIE, cookie),
                (header::CACHE_CONTROL, "no-store".into()),
            ],
            Json(json!({"ok": true})),
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "review sign-in"),
    }
}

/// A session of the demo user, or `None` where its address is an admin's.
async fn sign_in(app: &AppState) -> Result<Option<String>, crate::database::DbErr> {
    if app.admins.is_named(DEMO_EMAIL) {
        tracing::warn!("review login refused: the demo email is in ADMIN_EMAILS");
        return Ok(None);
    }
    // `start_session` gives the demo user its team, with the default social set.
    let user = demo_user(app).await?;
    start_session(app, user.id).await.map(Some)
}

async fn demo_user(app: &AppState) -> Result<User, crate::database::DbErr> {
    if let Some(user) = find_user(app, DEMO_EMAIL).await? {
        return Ok(user);
    }
    // Two first calls at once: the second insert is a no-op.
    let id = uuid::Uuid::now_v7();
    app.within(async {
        db::query!(
            "INSERT INTO users (id, email, name) VALUES ({id}, {DEMO_EMAIL}, {DEMO_NAME}) \
             ON CONFLICT (email) DO NOTHING"
        )
        .insert()
        .await
    })
    .await
    .map_err(crate::models::db_err)?;
    find_user(app, DEMO_EMAIL).await?.ok_or_else(|| {
        crate::database::DbErr::RecordNotFound("demo user vanished after insert".into())
    })
}

/// Whether `email` is the demo user's. The demo user (App Review) may not make what outlives its
/// link: a passkey, an API token or an invitation; `close` could not tell those from a reviewer's
/// own, and a reviewer's flow (connect, publish, inbox) needs none of them.
pub fn is_demo_email(email: &str) -> bool {
    email == DEMO_EMAIL
}

/// Whether `user_id` is the demo user. `teams::change_member` refuses to demote or remove it
/// where it is an owner: someone signed in through the link could otherwise make their own
/// account an owner and take the demo user out, and `close` would no longer find the team.
pub async fn is_demo_now(user_id: uuid::Uuid) -> laravel::Result<bool> {
    Ok(User::query()
        .filter(User::id.eq(user_id) & User::email.eq(DEMO_EMAIL))
        .first()
        .await?
        .is_some())
}

/// Run at start when `REVIEW_LOGIN_PASSWORD` is unset: the AI apps the demo user connected (the
/// only way it can hold a token) stop working, even while the link stays on.
pub async fn revoke_apps(
    db: &crate::database::DatabaseConnection,
) -> Result<(), crate::database::DbErr> {
    use crate::database::{ConnectionTrait, DbBackend, Statement};
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE api_tokens SET revoked_at = now() WHERE revoked_at IS NULL \
         AND created_by IN (SELECT id FROM users WHERE email = $1)",
        [DEMO_EMAIL.into()],
    ))
    .await?;
    Ok(())
}

/// Run at start when neither variable is set: with the sign-in switched off, what it handed
/// out goes too. A session from it lasts 30 days, and a passkey or API token made in one would
/// last for ever, so removing the variable alone would leave the demo team open to anyone who
/// once had the link.
pub async fn close(db: &crate::database::DatabaseConnection) -> Result<(), crate::database::DbErr> {
    use crate::database::{ConnectionTrait, DbBackend, Statement};
    const DEMO: &str = "(SELECT id FROM users WHERE email = $1)";
    // Every team the demo user is in, whatever its role there: a token or invitation of theirs
    // is a way back in whoever made it, since anyone signed in as the demo user could have added
    // an admin first. The demo user cannot be taken out of a team it owns (`is_demo`), so none
    // it made is missed.
    let teams = format!("(SELECT team_id FROM team_user WHERE user_id IN {DEMO})");
    let bind =
        |sql: String| Statement::from_sql_and_values(DbBackend::Postgres, sql, [DEMO_EMAIL.into()]);
    for sql in [
        format!("DELETE FROM sessions WHERE user_id IN {DEMO}"),
        format!("DELETE FROM passkeys WHERE user_id IN {DEMO}"),
        format!(
            "UPDATE api_tokens SET revoked_at = now() \
             WHERE revoked_at IS NULL AND (created_by IN {DEMO} OR team_id IN {teams})"
        ),
        format!("DELETE FROM team_invitations WHERE invited_by IN {DEMO} OR team_id IN {teams}"),
    ] {
        db.execute_raw(bind(sql)).await?;
    }
    // Members are left alone: the operator may have joined the demo team to set it up. They
    // are told, because a member added through the link still has the team.
    let others = format!(
        "SELECT count(*) AS n FROM team_user WHERE team_id IN {teams} AND user_id NOT IN {DEMO}"
    );
    let n: i64 = match db.query_one_raw(bind(others)).await? {
        Some(row) => row.try_get("", "n")?,
        None => 0,
    };
    if n > 0 {
        tracing::warn!(
            members = n,
            "review login is off, but the demo team has other members: check its Team page"
        );
    }
    Ok(())
}
