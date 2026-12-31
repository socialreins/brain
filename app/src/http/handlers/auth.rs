//! Sign-in by magic link and server-side sessions.
//!
//! `POST /auth/link` emails a link, `GET /auth/magic/{token}` shows a sign-in button that posts
//! it to `POST /auth/magic`, which uses it once and sets the session cookie, `GET /auth/me` returns the signed-in user, `PATCH /auth/me` renames them, `POST /auth/terms` records their
//! agreement to the Terms of Service and the Privacy Policy (`TERMS_VERSION`), `POST /auth/logout` ends the session.
//! Every sign-in gives a user without a team a personal one (see `teams::ensure_team`).
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use crate::http::extract::State;
use axum::{
    extract::{Form, FromRequest, FromRequestParts, Path, Request},
    http::{header, request::Parts, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    Json,
};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use laravel::db;
use laravel::model::{create, update};
use laravel::time::ToSpan;
use serde::de::DeserializeOwned;
use serde_json::json;
use socialreins_core::{email, team, token};

use crate::http::handlers::teams;
use crate::http::handlers::waitlist::{self, error, rejected, Reply};
use crate::http::requests::auth::{AcceptedTerms, LinkRequest, NewName, Redeem};
use crate::http::resources::waitlist::Error;
use crate::services::rate_limit::{self, ClientIp};
use crate::services::turnstile;
use crate::{
    config::origin,
    mail::escape,
    models::{chrono_of, db_err, MagicLink, Session, User},
    state::AppState,
};

/// The session cookie's name over https: the `__Host-` prefix makes the browser refuse one a
/// sibling subdomain set (it must be Secure, Path=/ and carry no Domain attribute).
pub const SESSION_COOKIE: &str = "__Host-sr_session";
/// The plain name on a local `http://` BRAIN_URL, where a `__Host-` cookie cannot be set because
/// it must be Secure. Over https the old unprefixed name is no longer read.
const PLAIN_SESSION_COOKIE: &str = "sr_session";
/// The version of the Terms of Service and Privacy Policy the app asks a person to accept: the
/// date the text last changed. Bump it and everyone is asked again, since `users.terms_version`
/// holds what each account agreed to.
pub const TERMS_VERSION: &str = "2026-11-30";
const LINK_MINUTES: i64 = 15;
const SESSION_DAYS: i64 = 30;
/// Unexpired links one email can hold; past it, `POST /auth/link` sends nothing.
const MAX_LIVE_LINKS: u64 = 3;
/// Longest display name, in characters after trimming.
const MAX_USER_NAME_CHARS: usize = 80;
/// "No account" emails one address can get a day from login attempts.
const LOGIN_NOTICES_PER_DAY: i64 = 3;
/// Sign-in links a day to addresses that have no account yet: from one IP, and from everyone.
const SIGN_UP_LINKS_PER_IP_PER_DAY: i64 = 20;
const SIGN_UP_LINKS_PER_DAY: i64 = 1000;
const SIGN_UP_LINKS_BUCKET: &str = "signup:link";

pub fn internal(e: impl std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %e, what, "auth query failed");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal").into_response()
}

/// Same 202, at the same speed, for a new email, a known one, and one refused by
/// `REGISTRATION_DISABLED` or `SIGNUP_DOMAINS` (which goes on the waitlist instead, see
/// `send_link`): the lookup, insert and mail all run after the reply, so neither the body nor
/// the timing says whether an account exists.
pub async fn request_link(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    req: Request,
) -> Response {
    if !app.limiters.magic_link.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
    }
    let body = match Json::<LinkRequest>::from_request(req, &()).await {
        Ok(Json(body)) => body,
        Err(r) => return rejected(&r).into_response(),
    };
    let Some(email) = email::normalize(&body.email) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_email").into_response();
    };
    let name = match body.name.as_deref() {
        Some(raw) => match team::name_up_to(raw, MAX_USER_NAME_CHARS) {
            Some(name) => Some(name),
            None => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name").into_response(),
        },
        None => None,
    };
    let token = body.turnstile_token.as_deref();
    if let Err(r) = turnstile::check(app.site.turnstile.as_ref(), token, ip).await {
        return r.into_response();
    }
    let sending = crate::mail::Sending::begin();
    crate::http::task::spawn(async move {
        let _sending = sending;
        if let Err(e) = send_link(&app, ip, email, name, body.login_only).await {
            tracing::error!(error = %e, "magic link not sent");
        }
    });
    (StatusCode::ACCEPTED, Json(json!({"status": "sent"}))).into_response()
}

/// A sign-in link to the signed-in user's own email, for confirming it is still them before an
/// action that needs a fresh sign-in (`reauth_required`). No body and no captcha: the session
/// names the email. The same per-IP limit and live-link cap as `POST /auth/link`.
pub async fn request_own_link(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    _: FromWeb,
    CurrentUser(user, _): CurrentUser,
) -> Response {
    if !app.limiters.magic_link.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
    }
    let sending = crate::mail::Sending::begin();
    crate::http::task::spawn(async move {
        let _sending = sending;
        if let Err(e) = send_link(&app, ip, user.email, None, true).await {
            tracing::error!(error = %e, "own magic link not sent");
        }
    });
    (StatusCode::ACCEPTED, Json(json!({"status": "sent"}))).into_response()
}

/// Errors carry the failure only, never the email or the token. A sign-up refused to a new email
/// puts it on the waitlist (source `signup`) under the waitlist's own rules: one confirmation
/// email at most hourly, within its per-IP and daily caps, none once verified. A refused login
/// attempt gets nothing.
async fn send_link(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    email: String,
    name: Option<String>,
    login_only: bool,
) -> Result<(), String> {
    let known = find_user(app, &email)
        .await
        .map_err(|e| format!("user lookup: {e}"))?
        .is_some();
    if !known
        && !may_sign_up(app, &email)
            .await
            .map_err(|e| format!("sign-up check: {e}"))?
    {
        if login_only {
            return Ok(());
        }
        let secret = waitlist::add(&email, Some("signup".into()))
            .await
            .map_err(|e| format!("waitlist add: {e}"))?;
        if let Some(secret) = secret {
            waitlist::send_confirmation(app, ip, &email, &secret, waitlist::SIGN_UP_CLOSED).await;
        }
        return Ok(());
    }
    if login_only && !known {
        return send_no_account_notice(app, &email).await;
    }
    // A link to an address with no account is mail to wherever a stranger points it, so it has a
    // daily allowance, per IP and overall. An existing account's link is never counted: using
    // the allowance up cannot keep anyone out.
    let mut reserved = Vec::new();
    if !known {
        let mut caps = vec![(SIGN_UP_LINKS_BUCKET.to_owned(), SIGN_UP_LINKS_PER_DAY)];
        if let Some(ip) = ip {
            caps.push((
                format!("{SIGN_UP_LINKS_BUCKET}:ip:{}", rate_limit::bucket(ip)),
                SIGN_UP_LINKS_PER_IP_PER_DAY,
            ));
        }
        let Some(ids) = rate_limit::daily_reserve(&app.db, &caps)
            .await
            .map_err(|e| format!("sign-up link cap: {e}"))?
        else {
            tracing::warn!("sign-up link not sent: daily cap reached");
            return Ok(());
        };
        reserved = ids;
    }
    let sent: Result<bool, String> = async {
        MagicLink::query()
            .filter(MagicLink::expires_at.is_past())
            .delete()
            .await
            .map_err(|e| format!("magic link cleanup: {e}"))?;
        let Some(secret) = insert_capped_link(&email, name)
            .await
            .map_err(|e| format!("magic link insert: {e}"))?
        else {
            return Ok(false);
        };
        let url = format!("{}/auth/magic/{secret}", app.site.brain_url);
        let text = format!(
            "Here is your sign-in link for SocialReins.\n\nSign in to SocialReins:\n\n{url}\n\nIt works once and expires in \
             {LINK_MINUTES} minutes. If you did not ask for it, ignore this email.\n"
        );
        if let Err(e) = crate::mail::send(&email, "Your sign-in link", text, &app.site.web_url)
            .await
        {
            rate_limit::note(&app.db, crate::mail::SIGNIN_FAILED).await;
            return Err(format!("mail: {e}"));
        }
        Ok(true)
    }
    .await;
    // Only a link that went out uses the allowance up.
    if !matches!(sent, Ok(true)) {
        rate_limit::daily_refund(&app.db, &reserved).await;
    }
    sent.map(|_| ())
}

/// Tells an email with no account how to create one, at most `LOGIN_NOTICES_PER_DAY` times. The
/// count is its own, so login attempts never use up the links a sign-up needs.
async fn send_no_account_notice(app: &AppState, email: &str) -> Result<(), String> {
    let caps = [(
        format!("login_notice:{}", token::hash(email)),
        LOGIN_NOTICES_PER_DAY,
    )];
    let reserved = rate_limit::daily_reserve(&app.db, &caps)
        .await
        .map_err(|e| format!("notice cap: {e}"))?;
    if reserved.is_none() {
        return Ok(());
    }
    let text = format!(
        "Someone tried to log in to SocialReins with this email, but it has no account yet.\n\n\
         Create an account:\n\n{}/signup\n\nIf this was not you, ignore this email.\n",
        app.site.web_url
    );
    let sent = crate::mail::send(
        email,
        "No SocialReins account for this email",
        text,
        &app.site.web_url,
    )
    .await;
    if let Err(e) = sent {
        rate_limit::note(&app.db, crate::mail::SIGNIN_FAILED).await;
        return Err(format!("mail: {e}"));
    }
    Ok(())
}

/// Stores a new link unless `email` already holds `MAX_LIVE_LINKS` unexpired ones, which caps
/// mail to one inbox no matter how many IPs ask. The count and insert run under a per-email
/// advisory lock, so concurrent requests cannot both pass the check. Returns the new token.
async fn insert_capped_link(email: &str, name: Option<String>) -> Result<Option<String>, DbErr> {
    db::transaction(async |_| {
        db::query!("SELECT pg_advisory_xact_lock(hashtext({email}))")
            .select()
            .await?;
        let live = MagicLink::query()
            .filter(MagicLink::email.eq(email))
            .filter(MagicLink::expires_at.is_future())
            .count()
            .await?;
        if live >= MAX_LIVE_LINKS {
            return Ok(None);
        }
        let secret = token::new();
        create!(MagicLink {
            token_hash: token::hash(&secret),
            email,
            name,
            expires_at: (laravel::now() + LINK_MINUTES.minutes()).timestamp(),
        })
        .await?;
        Ok(Some(secret))
    })
    .await
    .map_err(db_err)
}

pub(crate) async fn find_user(
    app: &AppState,
    email: &str,
) -> Result<Option<User>, crate::database::DbErr> {
    app.within(User::query().filter(User::email.eq(email)).first())
        .await
        .map_err(db_err)
}

/// Whether a new account for `email` may be created.
enum SignUp {
    Allowed,
    /// Closed registration without `OWNER_EMAIL`: only if no account exists yet.
    FirstOnly,
    Refused,
}

/// The sign-up rules in force: `mode` is `open`, `closed` or `domains`.
pub(crate) struct SignupRules {
    pub mode: String,
    pub domains: Vec<String>,
    /// From `signup_settings` (the admin console), not from the env.
    pub saved: bool,
}

/// The rules saved from the admin console, else `REGISTRATION_DISABLED` and `SIGNUP_DOMAINS`.
/// The one place the sign-up gate and the admin console read them.
pub(crate) async fn signup_rules(app: &AppState) -> Result<SignupRules, DbErr> {
    let sql = "SELECT mode, domains FROM signup_settings";
    let stmt = Statement::from_string(DbBackend::Postgres, sql);
    if let Some(row) = app.db.query_one_raw(stmt).await? {
        let domains: serde_json::Value = row.try_get("", "domains")?;
        return Ok(SignupRules {
            mode: row.try_get("", "mode")?,
            // An unreadable list is an error, never an empty (open) one.
            domains: serde_json::from_value(domains)
                .map_err(|e| DbErr::Custom(format!("signup_settings.domains: {e}")))?,
            saved: true,
        });
    }
    let mode = if app.site.registration_disabled {
        "closed"
    } else if app.site.signup_domains.is_empty() {
        "open"
    } else {
        "domains"
    };
    Ok(SignupRules {
        mode: mode.into(),
        domains: app.site.signup_domains.clone(),
        saved: false,
    })
}

/// Mode `domains` admits anyone whose domain or exact address is listed, `open` anyone. `closed`
/// admits only, with no `OWNER_EMAIL`, whoever signs up first (from a listed domain, when any is
/// listed). `OWNER_EMAIL`, admins named in the console, invited emails and approved waitlist emails are
/// always admitted.
async fn sign_up(app: &AppState, email: &str) -> Result<SignUp, DbErr> {
    let rules = signup_rules(app).await?;
    // Domain entries have no `@` and email entries do, so one equality test serves both.
    // Only `closed` may have no list: `domains` with none admits nobody.
    let domain_ok = rules.mode == "open"
        || (rules.mode == "closed" && rules.domains.is_empty())
        || email
            .rsplit_once('@')
            .is_some_and(|(_, d)| rules.domains.iter().any(|a| a == d || a == email));
    if (domain_ok && rules.mode != "closed")
        || app.site.owner_email.as_deref() == Some(email)
        || app.admins.is_saved(email)
        || teams::invited(&app.db, email).await?
        || waitlist::approved(email).await?
    {
        return Ok(SignUp::Allowed);
    }
    Ok(match app.site.owner_email {
        None if domain_ok => SignUp::FirstOnly,
        _ => SignUp::Refused,
    })
}

/// `sign_up` as a yes or no, without the lock `create_first_user` takes: for deciding whether
/// to send a link at all.
pub(crate) async fn may_sign_up(app: &AppState, email: &str) -> Result<bool, DbErr> {
    Ok(match sign_up(app, email).await? {
        SignUp::Allowed => true,
        SignUp::FirstOnly => app
            .within(User::query().first())
            .await
            .map_err(db_err)?
            .is_none(),
        SignUp::Refused => false,
    })
}

/// `SignUp::FirstOnly`: creates the account only if none exists. The advisory lock makes
/// concurrent first sign-ups take turns, so exactly one sees an empty `users` table.
async fn create_first_user(
    app: &AppState,
    email: &str,
    name: Option<&str>,
) -> Result<Option<User>, DbErr> {
    const FIRST_ACCOUNT_LOCK: i64 = 0x0053_5246_4952_5354; // "SRFIRST"
    app.within(db::transaction(async |_| {
        db::query!("SELECT pg_advisory_xact_lock({FIRST_ACCOUNT_LOCK})")
            .select()
            .await?;
        if User::query().first().await?.is_some() {
            return Ok(None);
        }
        create_user(email, name).await.map(Some)
    }))
    .await
    .map_err(db_err)
}

/// The account for `email`, created under the sign-up rules when there is none (`true` when it
/// was); `None` when sign-up is closed to it. Every sign-in method creates accounts here.
pub(crate) async fn user_for_sign_in(
    app: &AppState,
    email: &str,
    name: Option<&str>,
) -> Result<Option<(User, bool)>, DbErr> {
    if let Some(user) = find_user(app, email).await? {
        return Ok(Some((user, false)));
    }
    let created = match sign_up(app, email).await? {
        SignUp::Allowed => Some(app.within(create_user(email, name)).await.map_err(db_err)?),
        SignUp::FirstOnly => create_first_user(app, email, name).await?,
        SignUp::Refused => None,
    };
    Ok(created.map(|user| (user, true)))
}

/// Lands on `{WEB_URL}/login?error=...` when the link cannot be used.
pub(crate) fn refused(app: &AppState, code: &str) -> Response {
    Redirect::to(&format!("{}/login?error={code}", app.site.web_url)).into_response()
}

/// `GET /auth/magic/{token}`: a page whose button posts the token back. Opening the link does
/// not use it up, so mail scanners that prefetch links cannot burn it, and a link alone cannot
/// sign a browser in without a click. The page names the address the link signs in, and a browser
/// already signed in as someone else gets no button: a forwarded link must not silently replace
/// the account in use.
pub async fn confirm_page(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(secret): Path<String>,
) -> Response {
    if !magic_token(&secret) {
        return refused(&app, "invalid_link");
    }
    let link = match MagicLink::query()
        .filter(MagicLink::token_hash.eq(token::hash(&secret)))
        .filter(MagicLink::expires_at.is_future())
        .first()
        .await
    {
        Ok(Some(link)) => link,
        Ok(None) => return refused(&app, "invalid_link"),
        Err(e) => return internal(e, "magic link lookup"),
    };
    let current = match signed_in(&app, &headers).await {
        Ok(current) => current,
        Err(e) => return internal(e, "session lookup"),
    };
    let current_email = current.as_ref().map(|c| c.0.email.as_str());
    let (status, title, body) = match current_email {
        Some(current) if current != link.email => return mismatch_page(&app, current, &link.email),
        current => {
            let label = match current {
                Some(_) => "Continue",
                None => "Sign in",
            };
            (
                StatusCode::OK,
                "Sign in to SocialReins",
                format!(
                    "<p>This link signs in <strong>{}</strong>.</p>\
                     <form method=\"post\" action=\"/auth/magic\">\
                     <input type=\"hidden\" name=\"token\" value=\"{secret}\">\
                     <button type=\"submit\">{label} as {}</button></form>\
                     <p class=\"note\">If this is not your email, close this page.</p>",
                    escape(&link.email),
                    escape(&link.email)
                ),
            )
        }
    };
    sign_in_page(&app, status, title, body)
}

/// The account-conflict page, also used when a form opened before the browser signed in is posted.
fn mismatch_page(app: &AppState, current: &str, target: &str) -> Response {
    let body = format!(
        "<p>This browser is signed in as <strong>{}</strong>.</p>\
         <p>The link is for <strong>{}</strong>. It was not used. Sign out before opening it again,\
         or open it in a private window.</p>",
        escape(current),
        escape(target)
    );
    sign_in_page(app, StatusCode::CONFLICT, "Use another account?", body)
}

/// One HTML response for the confirmation and conflict pages.
///
/// Chrome checks `form-action` on every redirect after the post too, and a used link redirects to
/// the web app, so the policy names that origin: without it the button does nothing when web and
/// brain have separate addresses.
fn sign_in_page(app: &AppState, status: StatusCode, title: &str, body: String) -> Response {
    let policy = format!(
        "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; \
         form-action 'self' {}; base-uri 'none'; frame-ancestors 'none'",
        origin(&app.site.web_url)
    );
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title>\
         <link rel=\"icon\" href=\"/icon.svg\" type=\"image/svg+xml\">\
         <style>body{{margin:0;background:#faf8f6;color:#121212;font:16px/1.5 \
         -apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif}}\
         main{{max-width:420px;margin:12vh auto;padding:28px;background:#fff;border:1px solid \
         #e7e1dc;border-radius:12px}}h1{{margin:0 0 16px;font-size:24px}}p{{margin:0 0 16px}}\
         strong{{overflow-wrap:anywhere}}button{{width:100%;padding:12px 16px;border:0;\
         border-radius:8px;background:#121212;color:#fff;font:inherit;font-weight:700;\
         cursor:pointer}}.note{{margin:16px 0 0;color:#57534e;font-size:14px}}</style></head>\
         <body><main><h1>{title}</h1>{body}</main></body></html>"
    );
    (
        status,
        [
            (header::CACHE_CONTROL, "no-store".to_owned()),
            // Not no-referrer: that makes the browser send `Origin: null` on the form post.
            (header::REFERRER_POLICY, "same-origin".to_owned()),
            (header::X_FRAME_OPTIONS, "DENY".to_owned()),
            (header::CONTENT_SECURITY_POLICY, policy),
        ],
        Html(page),
    )
        .into_response()
}

/// Only our own 64-hex tokens reach the page.
fn magic_token(secret: &str) -> bool {
    secret.len() == 64 && secret.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `POST /auth/magic` with form field `token`: uses the link once and starts the session.
/// Only the button on brain's own page may post here, so another site cannot sign a browser
/// in to an account of its choosing (login CSRF), and a browser already signed in as a different
/// account is refused instead of switched.
pub async fn redeem(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Form(Redeem { token: secret }): Form<Redeem>,
) -> Response {
    if !app.limiters.magic_link.allow(&app.db, ip).await {
        return error(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
    }
    if !from_brain(&app, &headers) {
        return error(StatusCode::FORBIDDEN, "forbidden_origin").into_response();
    }
    let hash = token::hash(&secret);
    let link = match MagicLink::find(hash.clone()).await {
        Ok(Some(link)) => link,
        Ok(None) => return refused(&app, "invalid_link"),
        Err(e) => return internal(e, "magic link lookup"),
    };
    // A link for another account must not replace the current session. Check again here, so a
    // hand-built post cannot bypass the warning page, and leave the link usable in its own browser.
    match signed_in(&app, &headers).await {
        Ok(Some(current)) if current.0.email != link.email => {
            return mismatch_page(&app, &current.0.email, &link.email);
        }
        Ok(_) => {}
        Err(e) => return internal(e, "session lookup"),
    }
    // Whoever deletes the row owns the link, so two concurrent opens cannot both sign in.
    match MagicLink::query()
        .filter(MagicLink::token_hash.eq(hash))
        .delete()
        .await
    {
        Ok(1) => {}
        Ok(_) => return refused(&app, "invalid_link"),
        Err(e) => return internal(e, "magic link delete"),
    }
    if link.expires_at < laravel::now().timestamp() {
        return refused(&app, "invalid_link");
    }
    let user = match user_for_sign_in(&app, &link.email, link.name.as_deref()).await {
        Ok(Some((user, _))) => user,
        Ok(None) => return refused(&app, "registration_disabled"),
        Err(e) => return internal(e, "sign-in user"),
    };
    match start_session(&app, user.id).await {
        // Into the app: `_` stands for "my team" and the web app swaps in the real address. The web
        // root is the marketing page, which a signed-in person does not want to land on.
        Ok(cookie) => (
            [(header::SET_COOKIE, cookie)],
            Redirect::to(&format!("{}/t/_/home", app.site.web_url)),
        )
            .into_response(),
        Err(e) => internal(e, "session insert"),
    }
}

/// Stores a new 30-day session for `user_id` and returns its `Set-Cookie` value. Every sign-in
/// method ends here, so this is where a user without a team gets their personal one.
pub(crate) async fn start_session(app: &AppState, user_id: uuid::Uuid) -> Result<String, DbErr> {
    teams::ensure_team(app, user_id).await?;
    let secret = token::new();
    let expired = Session::query()
        .filter(Session::expires_at.is_past())
        .delete()
        .await;
    if let Err(e) = expired {
        tracing::warn!(error = %e, "expired session cleanup failed");
    }
    create!(Session {
        token_hash: token::hash(&secret),
        user_id,
        expires_at: (laravel::now() + SESSION_DAYS.days()).timestamp(),
    })
    .await
    .map_err(db_err)?;
    Ok(cookie(
        app,
        &secret,
        Duration::days(SESSION_DAYS).num_seconds(),
    ))
}

/// Deletes every session of `user_id` except the one hashed `keep`, after a credential change.
pub(crate) async fn end_other_sessions(user_id: uuid::Uuid, keep: &str) -> Result<(), DbErr> {
    Session::query()
        .filter(Session::user_id.eq(user_id))
        .filter(Session::token_hash.ne(keep))
        .delete()
        .await
        .map(|_| ())
        .map_err(db_err)
}

/// `Origin`, or the origin of `Referer` when a browser sent no `Origin`.
fn sent_origin(headers: &HeaderMap) -> Option<&str> {
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    value(header::ORIGIN).or_else(|| value(header::REFERER).map(origin))
}

/// The request came from BRAIN_URL's origin.
fn from_brain(app: &AppState, headers: &HeaderMap) -> bool {
    sent_origin(headers) == Some(origin(&app.site.brain_url))
}

/// Guard for state-changing calls the web app makes: like the check on `POST /auth/magic`, but
/// the origin must be one of `CORS_ORIGINS`. Otherwise `403 {"error":"forbidden_origin"}`, so
/// another site cannot drive a signed-in browser (CSRF) or sign it in (login CSRF).
pub struct FromWeb;

impl<S: Send + Sync> FromRequestParts<S> for FromWeb {
    type Rejection = Reply;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Reply> {
        let app = &crate::http::extract::app_of().await?;
        let sent = sent_origin(&parts.headers);
        if sent.is_some_and(|o| app.site.web_origins.iter().any(|w| w == o)) {
            Ok(Self)
        } else {
            Err(error(StatusCode::FORBIDDEN, "forbidden_origin"))
        }
    }
}

/// A JSON body, refused with the same JSON errors as `/v1`.
pub struct Body<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = Reply;

    async fn from_request(req: Request, state: &S) -> Result<Self, Reply> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(r) => Err(rejected(&r)),
        }
    }
}

/// Makes the account for `email`, or finds the one a concurrent call made.
pub(crate) async fn create_user(email: &str, name: Option<&str>) -> laravel::Result<User> {
    let name = name.unwrap_or_else(|| email.split('@').next().unwrap_or_default());
    let id = uuid::Uuid::now_v7();
    // Two links for one new email redeemed at once: the second insert is a no-op.
    db::query!(
        "INSERT INTO users (id, email, name) VALUES ({id}, {email}, {name}) \
         ON CONFLICT (email) DO NOTHING"
    )
    .insert()
    .await?;
    User::query()
        .filter(User::email.eq(email))
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("user vanished after insert"))
}

/// Whether this install is served over https (only a plain `http://` BRAIN_URL is local dev).
fn secure_site(app: &AppState) -> bool {
    !app.site.brain_url.starts_with("http://")
}

/// The session cookie's name for this install: `__Host-sr_session` over https, plain
/// `sr_session` on local http where the prefix cannot be set.
pub(crate) fn session_cookie_name(app: &AppState) -> &'static str {
    if secure_site(app) {
        SESSION_COOKIE
    } else {
        PLAIN_SESSION_COOKIE
    }
}

fn cookie(app: &AppState, value: &str, max_age: i64) -> String {
    named_cookie(app, session_cookie_name(app), "/", value, max_age)
}

/// An HttpOnly, SameSite=Lax cookie; `Secure` unless `BRAIN_URL` is plain http (local dev).
pub(crate) fn named_cookie(
    app: &AppState,
    name: &str,
    path: &str,
    value: &str,
    max_age: i64,
) -> String {
    let secure = if secure_site(app) { "; Secure" } else { "" };
    format!("{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
}

/// The value of cookie `name`.
pub(crate) fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value)
}

fn session_token<'a>(app: &AppState, headers: &'a HeaderMap) -> Option<&'a str> {
    cookie_value(headers, session_cookie_name(app))
}

/// The signed-in user and their session, from an unexpired session cookie;
/// `401 {"error":"unauthorized"}` otherwise.
pub struct CurrentUser(pub User, pub SignedSession);

/// The session behind a request: its token's hash and when it started.
pub struct SignedSession {
    pub token_hash: String,
    pub created_at: DateTime<FixedOffset>,
}

/// How long a session counts as a fresh sign-in, for changes a stolen old cookie must not make.
const RECENT_AUTH_MINUTES: i64 = 10;

impl CurrentUser {
    /// The session started within the last `RECENT_AUTH_MINUTES`.
    pub fn recent(&self) -> bool {
        self.1.created_at > Utc::now() - Duration::minutes(RECENT_AUTH_MINUTES)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for CurrentUser {
    type Rejection = Reply;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Reply> {
        let app = &crate::http::extract::app_of().await?;
        match signed_in(app, &parts.headers).await {
            Ok(Some(current)) => Ok(current),
            Ok(None) => Err(error(StatusCode::UNAUTHORIZED, "unauthorized")),
            Err(e) => {
                tracing::error!(error = %e, "session lookup failed");
                Err(error(StatusCode::INTERNAL_SERVER_ERROR, "internal"))
            }
        }
    }
}

/// How long a request's session or team read waits for the larger pool.
const LARGER_POOL_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Runs `read`, a lookup every request needs, on the larger pool, and on the framework's own when
/// that gave no answer soon: background work can hold the one, a few writes the other, and
/// neither alone may stop sign-in. `read` can run twice, so it must not write.
pub(crate) async fn on_either_pool<T, F: std::future::Future<Output = laravel::Result<T>>>(
    app: &AppState,
    read: impl Fn(db::Connection) -> F,
) -> laravel::Result<T> {
    let larger = read(app.db.laravel().clone());
    match tokio::time::timeout(LARGER_POOL_WAIT, larger).await {
        Ok(found) => found,
        Err(_) => read(db::default_connection()?).await,
    }
}

/// The user of an unexpired session cookie in `headers`, if any.
pub(crate) async fn signed_in(
    app: &AppState,
    headers: &HeaderMap,
) -> Result<Option<CurrentUser>, DbErr> {
    let Some(secret) = session_token(app, headers) else {
        return Ok(None);
    };
    // One round trip for the session and its user (two queries before every request otherwise).
    let hash = token::hash(secret);
    let found = app
        .within(async {
            let hash = &hash;
            let session = on_either_pool(app, |db| async move {
                db::query!(
                    &db,
                    "SELECT u.*, s.token_hash AS s_token_hash, s.created_at AS s_created_at \
                     FROM sessions s JOIN users u ON u.id = s.user_id \
                     WHERE s.token_hash = {hash} AND s.expires_at > now()"
                )
                .select_one()
                .await
            })
            .await?;
            let Some(row) = session else {
                return Ok(None);
            };
            let signed = SignedSession {
                token_hash: row.try_get("s_token_hash")?,
                created_at: chrono_of(row.try_get::<laravel::time::Timestamp>("s_created_at")?),
            };
            Ok::<_, laravel::Error>(Some((
                <User as laravel::db::FromRow>::from_row(&row)?,
                signed,
            )))
        })
        .await
        .map_err(db_err)?;
    Ok(found.map(|(user, session)| CurrentUser(user, session)))
}

/// `GET /auth/me` and the answer of a sign-in carry the terms the person agreed to:
/// `{accepted, version, current}`. `current` is the version of the text the app shows now, so a new
/// version asks everyone again; `version` is what this account agreed to, if anything.
pub(crate) fn terms_json(user: &User) -> serde_json::Value {
    let version = user.terms_version.as_deref();
    json!({
        "accepted": user.terms_accepted_at.is_some() && version == Some(TERMS_VERSION),
        "version": version,
        "current": TERMS_VERSION,
    })
}

/// The public fields of `user`, as `GET /auth/me` returns them.
///
/// `terms` is left out when `TERMS_REQUIRED=false` (a private self-host): the web app reads a missing
/// `terms` as "nothing to accept" and lets the person in.
pub(crate) fn user_json(app: &AppState, user: &User) -> Json<serde_json::Value> {
    let mut body = json!({
        "id": user.id,
        "email": user.email,
        "name": user.name,
        "username": user.username,
    });
    if app.settings.terms_required(app.site.terms_required) {
        body["terms"] = terms_json(user);
    }
    Json(body)
}

/// The user, plus `current_team` `{id, name, code, role}` and `is_admin` (a site admin: `ADMIN_EMAILS`, `OWNER_EMAIL`, named in the console, or the oldest
/// account while nobody is named).
/// `current_team` is the team the request names (see `InTeam`). Named in the `X-Team` header,
/// it also becomes the user's current team, so the web app's old addresses lead to the team
/// opened last. `?team=` does not switch: another site can send a browser to a link, but only
/// the web app's origins may send the header.
///
/// The answer of `GET /auth/me`.
pub async fn me(State(app): State<AppState>, headers: HeaderMap, t: teams::InTeam) -> Response {
    me_response(&app, &headers, &t).await
}

pub async fn me_response(app: &AppState, headers: &HeaderMap, t: &teams::InTeam) -> Response {
    let user = &t.current.0;
    if headers.contains_key(teams::TEAM_HEADER) && user.current_team_id != Some(t.team.id) {
        if let Err(e) = teams::set_current(user.id, t.team.id).await {
            return internal(e, "current team update");
        }
    }
    me_json(app, user, t).await
}

async fn me_json(app: &AppState, user: &User, t: &teams::InTeam) -> Response {
    let Json(mut body) = user_json(app, user);
    body["current_team"] = json!(teams::team_json(&t.team, t.role));
    body["is_admin"] = crate::http::handlers::waitlist::is_admin(app, &user.email)
        .await
        .into();
    Json(body).into_response()
}

/// Changes the signed-in user's display name. Replies with the same body as `GET /auth/me`.
#[utoipa::path(patch, path = "/auth/me", tag = "auth", request_body = NewName,
    security(("session" = [])),
    responses((status = 200, body = serde_json::Value, description = "As `GET /auth/me`"),
        (status = 401, body = Error), (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn rename(
    _: FromWeb,
    State(app): State<AppState>,
    t: teams::InTeam,
    Body(body): Body<NewName>,
) -> Response {
    let user = &t.current.0;
    let Some(name) = team::name_up_to(&body.name, MAX_USER_NAME_CHARS) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name").into_response();
    };
    let renamed = async {
        update!(User::query().filter(User::id.eq(user.id)) { name }).await?;
        User::find(user.id)
            .await?
            .ok_or_else(|| laravel::Error::msg("user vanished"))
    };
    match renamed.await {
        Ok(user) => me_json(&app, &user, &t).await,
        Err(e) => internal(e, "user rename"),
    }
}

/// `POST /auth/terms`: records that the signed-in person agreed to the Terms of Service and the
/// Privacy Policy, at the version they were shown, and answers `{accepted, version, current}`. A
/// version that is not `TERMS_VERSION` is refused (`422 stale_terms`), so a page left open across a
/// change of the text can never record agreement to words nobody was shown. Posting the current
/// version again changes nothing, and keeps the first `terms_accepted_at`.
#[utoipa::path(post, path = "/auth/terms", tag = "auth", request_body = AcceptedTerms,
    security(("session" = [])),
    responses((status = 200, body = serde_json::Value,
            description = "As `terms` in `GET /auth/me`"),
        (status = 401, body = Error), (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn accept_terms(
    _: FromWeb,
    State(app): State<AppState>,
    CurrentUser(user, _): CurrentUser,
    Body(body): Body<AcceptedTerms>,
) -> Response {
    if body.version != TERMS_VERSION {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "stale_terms").into_response();
    }
    // One statement, and only when the agreement is not recorded yet: a second post keeps the time
    // of the first, so the record stays the moment the person actually agreed.
    let sql = "UPDATE users SET terms_version = $2, \
               terms_accepted_at = COALESCE(terms_accepted_at, now()), updated_at = now() \
               WHERE id = $1 AND terms_version IS DISTINCT FROM $2";
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [user.id.into(), TERMS_VERSION.into()],
    );
    if let Err(e) = app.db.execute_raw(stmt).await {
        return internal(e, "terms update");
    }
    let read = match User::find(user.id).await {
        Ok(Some(user)) => user,
        Ok(None) => return internal("user vanished", "terms update"),
        Err(e) => return internal(e, "terms lookup"),
    };
    Json(terms_json(&read)).into_response()
}

/// `POST /auth/logout`: only the web app's origins, so another site cannot sign a user out.
pub async fn logout(_: FromWeb, State(app): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(secret) = session_token(&app, &headers) {
        let deleted = Session::query()
            .filter(Session::token_hash.eq(token::hash(secret)))
            .delete()
            .await;
        if let Err(e) = deleted {
            return internal(e, "session delete");
        }
    }
    let clear = cookie(&app, "", 0);
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, clear)]).into_response()
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(rename, accept_terms))]
pub struct Doc;
