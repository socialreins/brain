//! The socialreins.com waitlist: `POST /v1/waitlist` joins and emails a confirmation link to the
//! web app, which posts its token to `POST /v1/waitlist/verify`, `POST /v1/waitlist/name` adds an
//! optional name for the signup that just joined, `GET /v1/waitlist/count` counts every
//! signup, verified or not, and `GET /v1/admin/waitlist` lists them for `ADMIN_EMAILS` (approve and delete: `admin.rs`).
use crate::bridge::Old;
use std::time::{Duration as StdDuration, Instant};

use axum::{
    extract::{rejection::QueryRejection, FromRequest, Query, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use laravel::db;
use laravel::model::{create, update};
use laravel::time::{Timestamp, ToSpan};
use socialreins_core::token;
use uuid::Uuid;

use crate::http::handlers::auth::{internal, CurrentUser};
use crate::http::requests::waitlist::{AdminQuery, NameBody, NewSignup, VerifyBody};
use crate::http::resources::waitlist::{
    AdminSignup, AdminWaitlist, Count, Error, Joined, Status, Verified,
};
use crate::models::{chrono_of, db_err, WaitlistSignup};
use crate::services::rate_limit::{self, daily_refund, daily_reserve, ClientIp};
use crate::state::AppState;

const MAX_SOURCE_LEN: usize = 100;
const MAX_NAME_LEN: usize = 80;
/// How long after joining the `name_token` of `POST /v1/waitlist` may set the name.
const NAME_WINDOW_HOURS: i64 = 1;
/// An unverified signup older than this is stale: the admin list can leave it out.
const STALE_DAYS: i64 = 30;
/// An unverified email gets at most one confirmation email per hour, however often it signs up.
const RESEND_AFTER_HOURS: i64 = 1;
/// Confirmation emails across all signups per rolling 24 hours, since the form has no captcha.
const CONFIRMATIONS_PER_DAY: i64 = 500;
/// Confirmation emails one client IP (IPv6 by /64) may trigger per rolling 24 hours, so one
/// source cannot use up the global allowance.
const CONFIRMATIONS_PER_IP_PER_DAY: i64 = 20;
const CONFIRMATIONS_BUCKET: &str = "waitlist:confirm";
/// How long `GET /v1/waitlist/count` serves its cached number.
const COUNT_TTL: StdDuration = StdDuration::from_secs(30);
/// What the admin list shows without `?limit=`: the newest 1000 signups, as before paging.
const ADMIN_LIST_LIMIT: u64 = 1000;
/// The most rows one page may ask for with `?limit=`.
const ADMIN_PAGE_MAX: u64 = 200;

// Brain's JSON answers live in `http::reply` (decision 0051); the controllers not moved yet reach them from here.
pub(crate) use crate::http::reply::{error, rejected, Reply};

/// `200 {"status":"ok","name_token":...}` for a new email and a known one alike. A new or unverified email gets a
/// confirmation link by email, at most once an hour, 20 a day per IP and 500 a day overall; the mail goes
/// out after the reply, so neither the body nor the timing says whether the email was already on
/// the list.
#[utoipa::path(post, path = "/waitlist", tag = "waitlist", request_body = NewSignup,
    responses((status = 200, body = Joined), (status = 400, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 500, body = Error)))]
pub async fn join(
    Old(State(app)): Old<State<AppState>>,
    Old(ClientIp(ip)): Old<ClientIp>,
    request: Request,
) -> Reply {
    // Counted before the body is read, so malformed requests use up the limit too.
    if !app.limiters.waitlist.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let body = match Json::<NewSignup>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(r) => return rejected(&r),
    };
    let Some(email) = socialreins_core::email::normalize(&body.email) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_email");
    };
    let source = body
        .source
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if source
        .as_ref()
        .is_some_and(|s| s.chars().count() > MAX_SOURCE_LEN)
    {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_source");
    }
    let name_token = token::new();
    let secret = match join_row(&email, source, Some(token::hash(&name_token))).await {
        Ok(secret) => secret,
        Err(e) => {
            tracing::error!(error = %e, "waitlist join failed");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    if let Some(secret) = secret {
        // A failed mail keeps the row and the ok reply; the error carries no email or token.
        let sending = crate::mail::Sending::begin();
        crate::http::task::spawn(async move {
            let _sending = sending;
            send_confirmation(&app, ip, &email, &secret, JOINED).await
        });
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "ok", "name_token": name_token})),
    )
}

/// The confirmation email's first line after `POST /v1/waitlist`.
pub(crate) const JOINED: &str = "Thanks for joining the SocialReins waitlist.";
/// The confirmation email's first line when sign-up refused the email and put it on the list.
pub(crate) const SIGN_UP_CLOSED: &str = "Sign-ups are closed for now. We've added you to the \
    waitlist and will email you when SocialReins is live.";

/// Puts `email` on the list (a known email keeps its first row and source) and claims a
/// confirmation for it (`claim_confirmation`). Returns the token to mail, if any.
pub(crate) async fn add(
    email: &str,
    source: Option<String>,
) -> Result<Option<String>, crate::database::DbErr> {
    join_row(email, source, None).await
}

/// `add`, storing `name_token_hash` on a new row only.
async fn join_row(
    email: &str,
    source: Option<String>,
    name_token_hash: Option<String>,
) -> Result<Option<String>, crate::database::DbErr> {
    // A known email keeps its first row (and its source): the reply is the same.
    WaitlistSignup::first_or_create(
        WaitlistSignup::email.eq(email),
        create!(WaitlistSignup {
            id: Uuid::now_v7(),
            source,
            name_token_hash,
            ..
        }),
    )
    .await
    .map_err(db_err)?;
    claim_confirmation(email).await
}

/// Puts `email` on the list as verified, for a mailbox Google vouches for. A known email keeps
/// its row and source and becomes verified if it was not.
pub(crate) async fn add_verified(email: &str, source: &str) -> Result<(), crate::database::DbErr> {
    let id = Uuid::now_v7();
    db::query!(
        "INSERT INTO waitlist_signups (id, email, source, verified_at) VALUES ({id}, {email}, {source}, now()) \
         ON CONFLICT (email) DO UPDATE \
         SET verified_at = COALESCE(waitlist_signups.verified_at, now())"
    )
    .insert()
    .await
    .map(|_| ())
    .map_err(db_err)
}

/// Gives the unverified `email` a new link token unless one went out in the last hour, and
/// returns it. One UPDATE checks and stamps, so concurrent signups cannot both send. A resend
/// replaces the token, so only the newest email's link works.
async fn claim_confirmation(email: &str) -> Result<Option<String>, crate::database::DbErr> {
    let now = laravel::now().timestamp();
    let secret = token::new();
    let hash = token::hash(&secret);
    let resendable = WaitlistSignup::verify_sent_at.is_null()
        | WaitlistSignup::verify_sent_at
            .lt((laravel::now() - RESEND_AFTER_HOURS.hours()).timestamp());
    let claimed = update!(WaitlistSignup::query()
        .filter(WaitlistSignup::email.eq(email))
        .filter(WaitlistSignup::verified_at.is_null())
        .filter(resendable) {
        verify_token_hash: hash,
        verify_sent_at: now,
    })
    .await
    .map_err(db_err)?;
    Ok((claimed == 1).then_some(secret))
}

/// Mails the link within the daily caps, per IP and global; both are checked before either is
/// counted, so a refused IP uses up none of the global allowance. Unsent (a cap reached or mail
/// failed), the claim is undone so the next signup of this email may try again; logs carry no
/// email or token.
pub(crate) async fn send_confirmation(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    email: &str,
    secret: &str,
    intro: &str,
) {
    let ip = ip.map_or_else(|| "unknown".into(), |ip| rate_limit::bucket(ip).to_string());
    let caps = [
        (
            format!("{CONFIRMATIONS_BUCKET}:ip:{ip}"),
            CONFIRMATIONS_PER_IP_PER_DAY,
        ),
        (CONFIRMATIONS_BUCKET.to_owned(), CONFIRMATIONS_PER_DAY),
    ];
    let reserved = match daily_reserve(&app.db, &caps).await {
        Ok(Some(ids)) => ids,
        Ok(None) => {
            tracing::warn!("waitlist confirmation not sent: daily cap reached");
            return unclaim(secret).await;
        }
        Err(e) => {
            tracing::error!(error = %e, "waitlist confirmation cap check failed");
            return unclaim(secret).await;
        }
    };
    let url = format!("{}/waitlist/verify?token={secret}", app.site.web_url);
    let text = format!(
        "{intro}\n\nConfirm my email:\n{url}\n\nIf you did not sign up, ignore this email.\n"
    );
    let subject = "Confirm your spot on the SocialReins waitlist";
    if let Err(e) = app
        .mailer
        .send(email, subject, text, &app.site.web_url)
        .await
    {
        tracing::error!(error = %e, "waitlist confirmation not sent");
        daily_refund(&app.db, &reserved).await;
        unclaim(secret).await;
    }
}

/// Clears `verify_sent_at` of the claim holding `secret`, so it does not hold back a resend.
async fn unclaim(secret: &str) {
    let hash = token::hash(secret);
    let cleared =
        update!(WaitlistSignup::query().filter(WaitlistSignup::verify_token_hash.eq(hash)) {
            verify_sent_at: None::<Timestamp>,
        })
        .await;
    if let Err(e) = cleared {
        tracing::warn!(error = %e, "waitlist confirmation unclaim failed");
    }
}

/// Confirms an email with the token from its confirmation link, which opens
/// `{WEB_URL}/waitlist/verify?token=...`; the web page posts it here, so a mail scanner that
/// opens the link changes nothing. The first call sets `verified_at`, later ones keep it.
/// `422 invalid_link` for a missing, malformed or unknown token. Shares the waitlist IP limit.
#[utoipa::path(post, path = "/waitlist/verify", tag = "waitlist", request_body = VerifyBody,
    responses((status = 200, body = Verified), (status = 400, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 500, body = Error)))]
pub async fn verify(
    Old(State(app)): Old<State<AppState>>,
    Old(ClientIp(ip)): Old<ClientIp>,
    request: Request,
) -> Reply {
    if !app.limiters.waitlist.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let secret = match Json::<VerifyBody>::from_request(request, &()).await {
        Ok(Json(body)) => body.token.unwrap_or_default(),
        Err(r) => return rejected(&r),
    };
    let invalid = || error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_link");
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return invalid();
    }
    let hash = token::hash(&secret);
    let marked = db::query!(
        "UPDATE waitlist_signups SET verified_at = COALESCE(verified_at, now()), name_token_hash = NULL \
         WHERE verify_token_hash = {hash}"
    )
    .update()
    .await;
    match marked {
        Ok(1) => (
            StatusCode::OK,
            Json(serde_json::json!({"status": "verified"})),
        ),
        Ok(_) => invalid(),
        Err(e) => {
            tracing::error!(error = %e, "waitlist verify failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

/// Adds the name of the signup that just joined, with the `name_token` its join answered, within
/// an hour of joining and until the email is verified (the first confirmation also drops the
/// token). The name is unproven: anyone may join with someone else's email first. `200 {"status":"ok"}` for any well-formed token, also one that opens
/// nothing (an email that was already on the list, or an expired token), so the answer reveals
/// nothing about the list. `422 invalid_link` for a malformed token, `422 invalid_name` for a
/// name that is empty, over 80 characters or holds a control character. Shares the waitlist IP
/// limit.
#[utoipa::path(post, path = "/waitlist/name", tag = "waitlist", request_body = NameBody,
    responses((status = 200, body = Status), (status = 400, body = Error),
        (status = 413, body = Error), (status = 415, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 500, body = Error)))]
pub async fn set_name(
    Old(State(app)): Old<State<AppState>>,
    Old(ClientIp(ip)): Old<ClientIp>,
    request: Request,
) -> Reply {
    if !app.limiters.waitlist.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let body = match Json::<NameBody>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(r) => return rejected(&r),
    };
    let secret = body.token.unwrap_or_default();
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_link");
    }
    let Some(name) = body.name.as_deref().and_then(clean_name) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name");
    };
    let window = (laravel::now() - NAME_WINDOW_HOURS.hours()).timestamp();
    let hash = token::hash(&secret);
    // Once the mailbox owner confirms, the name is frozen.
    let saved = update!(WaitlistSignup::query()
        .filter(WaitlistSignup::name_token_hash.eq(hash))
        .filter(WaitlistSignup::created_at.gt(window))
        .filter(WaitlistSignup::verified_at.is_null()) {
        name,
    })
    .await;
    match saved {
        Ok(_) => (StatusCode::OK, Json(serde_json::json!({"status": "ok"}))),
        Err(e) => {
            tracing::error!(error = %e, "waitlist name failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

/// A control character, or an invisible or direction-changing one (zero-width, line and
/// paragraph separators, bidi overrides and isolates, byte order mark).
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// `name` trimmed, if it is 1 to 80 characters without a `hidden` one.
fn clean_name(name: &str) -> Option<String> {
    let name = name.trim();
    let len = name.chars().count();
    ((1..=MAX_NAME_LEN).contains(&len) && !name.chars().any(hidden)).then(|| name.to_owned())
}

/// The number of signups (verified or not), for the landing page. Cached in memory for 30 seconds.
#[utoipa::path(get, path = "/waitlist/count", tag = "waitlist",
    responses((status = 200, body = Count), (status = 500, body = Error)))]
pub async fn count(Old(State(app)): Old<State<AppState>>) -> Response {
    match counted(&app).await {
        Ok(n) => Json(Count { count: n }).into_response(),
        Err(e) => internal(e, "waitlist count"),
    }
}

/// How many signups there are, from the 30 second cache or a fresh count. Shared by the old
/// route and the Laravel one (`socialreins-brain-laravel`).
pub async fn counted(app: &AppState) -> Result<u64, crate::database::DbErr> {
    let cached = *app
        .waitlist_count
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, n)) = cached.filter(|(at, _)| at.elapsed() < COUNT_TTL) {
        return Ok(n);
    }
    let n = WaitlistSignup::query().count().await.map_err(db_err)?;
    *app.waitlist_count
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Instant::now(), n));
    Ok(n)
}

impl From<WaitlistSignup> for AdminSignup {
    fn from(r: WaitlistSignup) -> Self {
        Self {
            id: r.id,
            email: r.email,
            source: r.source,
            name: r.name,
            created_at: chrono_of(r.created_at),
            verified_at: r.verified_at.map(chrono_of),
            approved_at: r.approved_at.map(chrono_of),
        }
    }
}

/// `%q%` for `LIKE`, with the wildcards in `q` escaped.
pub(crate) fn like(q: &str) -> String {
    let escaped = q
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// An admin approved `email` on the waitlist, so it may sign up whatever the sign-up rules say.
pub(crate) async fn approved(email: &str) -> Result<bool, crate::database::DbErr> {
    let found = WaitlistSignup::query()
        .filter(WaitlistSignup::email.eq(email))
        .filter(WaitlistSignup::approved_at.is_not_null())
        .count()
        .await
        .map_err(db_err)?;
    Ok(found > 0)
}

/// Whether `email` is a site admin (`admins.rs`): in `ADMIN_EMAILS`, `OWNER_EMAIL` or named in the
/// console, or the oldest account while nobody is named. A database error is no admin.
pub(crate) async fn is_admin(app: &AppState, email: &str) -> bool {
    match app.admins.is_admin(&app.db, email).await {
        Ok(admin) => admin,
        Err(e) => {
            tracing::error!(error = %e, "admin check failed");
            false
        }
    }
}

/// Every signup with whether it is verified, for a user in `ADMIN_EMAILS` (or `OWNER_EMAIL`) signed in with the
/// session cookie (API tokens do not reach it). `?limit=` (1 to 200) and `?offset=` page the newest-first list;
/// without `limit` it is the newest 1000.
#[utoipa::path(get, path = "/admin/waitlist", tag = "admin",
    security(("session" = [])), params(AdminQuery),
    responses((status = 200, body = AdminWaitlist), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 500, body = Error)))]
pub async fn admin_list(
    Old(State(app)): Old<State<AppState>>,
    Old(CurrentUser(user, _)): Old<CurrentUser>,
    Old(q): Old<Result<Query<AdminQuery>, QueryRejection>>,
) -> Response {
    if !is_admin(&app, &user.email).await {
        return error(StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let Ok(Query(q)) = q else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query").into_response();
    };
    // `limit` is 1 to 200; absent, the old cap of 1000 applies. `offset` must fit a database integer.
    let limit = q.limit.unwrap_or(ADMIN_LIST_LIMIT);
    let offset = q.offset.unwrap_or(0);
    if q.limit.is_some() && !(1..=ADMIN_PAGE_MAX).contains(&limit) || i64::try_from(offset).is_err()
    {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query").into_response();
    }
    let found = async {
        let total = WaitlistSignup::query().count().await.map_err(db_err)?;
        let verified = WaitlistSignup::query()
            .filter(WaitlistSignup::verified_at.is_not_null())
            .count()
            .await
            .map_err(db_err)?;
        // The filters of the list, built for the count and again for the page.
        let listed = || {
            let mut list = WaitlistSignup::query();
            if let Some(v) = q.verified {
                list = list.filter(if v {
                    WaitlistSignup::verified_at.is_not_null()
                } else {
                    WaitlistSignup::verified_at.is_null()
                });
            }
            if q.hide_stale == Some(true) {
                let cutoff = (laravel::now() - (STALE_DAYS * 24).hours()).timestamp();
                list = list.filter(
                    WaitlistSignup::verified_at.is_not_null()
                        | WaitlistSignup::approved_at.is_not_null()
                        | WaitlistSignup::created_at.ge(cutoff),
                );
            }
            if let Some(q) = q.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                // Stored emails are lowercase, so lowercasing `q` makes the match case-insensitive.
                // Cut at 200 characters, the cap the other admin lists put on `q`.
                let q: String = q.to_lowercase().chars().take(200).collect();
                list = list.filter(WaitlistSignup::email.like(like(&q)));
            }
            list
        };
        // What the filters match, before the cap takes its rows: the page says what it leaves out.
        let matched = listed().count().await.map_err(db_err)?;
        let rows = listed()
            .order_by(WaitlistSignup::created_at.desc())
            .order_by(WaitlistSignup::id.desc())
            .limit(limit)
            .offset(offset)
            .get()
            .await
            .map_err(db_err)?;
        Ok::<_, crate::database::DbErr>((total, verified, matched, rows))
    };
    let (total, verified, matched, rows) = match found.await {
        Ok(found) => found,
        Err(e) => return internal(e, "admin waitlist"),
    };
    let signups = rows.into_iter().map(AdminSignup::from).collect();
    Json(AdminWaitlist {
        total,
        verified,
        matched,
        signups,
    })
    .into_response()
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(join, verify, set_name, count, admin_list))]
pub struct Doc;
