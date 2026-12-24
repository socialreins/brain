//! Connect a Mastodon account on any server through the shared OAuth
//! flow (`oauth.rs`) with PKCE. `GET /connections/mastodon/redirect?host=mastodon.social`
//! normalises the server name (`connectors::mastodon::host`), counts the attempt against daily
//! caps per user and per team and server, checks the server answers `/api/v2/instance` as
//! Mastodon (on a public address only), registers SocialReins as an app there once (kept in
//! `mastodon_apps`, its secret sealed, and reused by every later connect on that server), then
//! sends the browser to the server's consent page. The server, the app's client id, the server's
//! limits and the verifier are sealed together with the state, so `GET
//! /connect/mastodon/callback/{host}` knows where to swap the code. Each server has a callback of its
//! own, and one that is not the server the connect started on is refused before any call: else a
//! made-up server could send the browser on to a real one and be handed that one's code. The account is saved as
//! `mastodon` with platform id `<account id>@<host>` and handle `@user@host`; `meta.host` is the
//! server and `meta.limits` its limits, refreshed daily (`refresh_limits`). Mastodon tokens do
//! not expire: there is no renewal, and a revoked one fails a post with "reconnect".
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, TransactionTrait};
use axum::{
    extract::{Path, Query},
    http::HeaderMap,
    response::Response,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use socialreins_core::{oauth::pkce_challenge, token};
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::connections::{save_account, AccountColumn, NewAccount};
use crate::http::handlers::{teams::InTeam, waitlist::Reply};
use crate::http::requests::mastodon::Start;
use crate::services::connectors::{
    bluesky::PostError,
    mastodon::{self, Limits},
};
use crate::services::oauth::{self, Callback};
use crate::services::rate_limit::daily_reserve;
use crate::state::AppState;

const PROVIDER: &str = "mastodon";
/// Daily caps on connect attempts (`rate_limit::daily_reserve`), failures included: per user,
/// and per team and server, so one team cannot hammer a server and strangers cannot use up
/// another team's attempts.
const PER_USER: i64 = 30;
const PER_HOST: i64 = 20;
/// Servers whose limits the daily job reads in one run.
const REFRESH_BATCH: i64 = 500;
/// Servers read at once by the daily job.
const REFRESH_AT_ONCE: usize = 8;
const LIMITS_LOCK: i64 = 0x004d_4153_544f_444e;

fn stmt(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// What rides sealed with the OAuth state: the verifier, the server, the app's client id and the
/// server's limits read at the start.
#[derive(Serialize, Deserialize)]
struct Flow {
    v: String,
    h: String,
    c: String,
    l: Limits,
}

fn seal(app: &AppState, flow: &Flow) -> String {
    let plain = serde_json::to_vec(flow).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(app.cipher.encrypt(&plain))
}

fn unseal(app: &AppState, sealed: &str) -> Option<Flow> {
    let bytes = URL_SAFE_NO_PAD.decode(sealed).ok()?;
    serde_json::from_slice(&app.cipher.decrypt(&bytes)?).ok()
}

/// The callback registered on `host`, and only there.
fn callback_uri(app: &AppState, host: &str) -> String {
    format!("{}/{host}", oauth::redirect_uri(app, PROVIDER))
}

/// The client id SocialReins has on `host` for this brain's callback and today's scopes,
/// registering it there the first time. Two connects registering at once both keep the row that won.
async fn client_id(app: &AppState, host: &str) -> Result<String, &'static str> {
    let redirect = callback_uri(app, host);
    let find = || async {
        app.db
            .query_one_raw(stmt(
                "SELECT client_id FROM mastodon_apps \
                 WHERE host = $1 AND redirect_uri = $2 AND scopes = $3",
                vec![
                    host.into(),
                    redirect.clone().into(),
                    mastodon::SCOPES.into(),
                ],
            ))
            .await
            .and_then(|row| {
                row.map(|r| r.try_get::<String>("", "client_id"))
                    .transpose()
            })
    };
    match find().await {
        Ok(Some(id)) => return Ok(id),
        Ok(None) => {}
        Err(e) => {
            tracing::error!(error = %e, "mastodon app read failed");
            return Err("internal");
        }
    }
    let (id, secret) = match app.connectors.mastodon.register(host, &redirect).await {
        Ok(found) => found,
        Err(e) => {
            log(&e, "app registration");
            return Err("mastodon_failed");
        }
    };
    // A row for an old callback (`BRAIN_URL` changed) or older scopes is replaced (tokens the old
    // app gave stay good on the server); one for this callback and these scopes is kept.
    let saved = app
        .db
        .execute_raw(stmt(
            "INSERT INTO mastodon_apps (host, client_id, client_secret, redirect_uri, scopes) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (host) DO UPDATE SET \
             client_id = EXCLUDED.client_id, client_secret = EXCLUDED.client_secret, \
             redirect_uri = EXCLUDED.redirect_uri, scopes = EXCLUDED.scopes, \
             created_at = now() \
             WHERE mastodon_apps.redirect_uri <> EXCLUDED.redirect_uri \
             OR mastodon_apps.scopes <> EXCLUDED.scopes",
            vec![
                host.into(),
                id.into(),
                app.cipher.encrypt(secret.as_bytes()).into(),
                redirect.clone().into(),
                mastodon::SCOPES.into(),
            ],
        ))
        .await;
    match saved {
        Ok(_) => {}
        Err(e) => {
            tracing::error!(error = %e, "mastodon app save failed");
            return Err("internal");
        }
    }
    match find().await {
        Ok(Some(id)) => Ok(id),
        Ok(None) => Err("internal"),
        Err(e) => {
            tracing::error!(error = %e, "mastodon app read failed");
            Err("internal")
        }
    }
}

/// `GET /connections/mastodon/redirect?host=...`: owners and admins of the current team only.
/// Lands back on the connections page with `connect_error` `invalid_host`, `not_mastodon`,
/// `mastodon_unreachable`, `mastodon_failed` or `rate_limited` when it cannot start.
pub async fn start(
    State(app): State<AppState>,
    Query(q): Query<Start>,
    t: Result<InTeam, Reply>,
) -> Response {
    let fail = |code| oauth::back_failed(&app, PROVIDER, code);
    let Ok(t) = t else {
        return fail("unauthorized");
    };
    if !t.role.manages() {
        return fail("forbidden");
    }
    let Some(host) = q.host.as_deref().and_then(mastodon::host) else {
        return fail("invalid_host");
    };
    // Counted before any call to the server, so attempts on servers that fail count too.
    let caps = [
        (format!("mastodon:user:{}", t.current.0.id), PER_USER),
        (format!("mastodon:host:{}:{host}", t.team.id), PER_HOST),
    ];
    match daily_reserve(&app.db, &caps).await {
        Ok(Some(_)) => {}
        Ok(None) => return fail("rate_limited"),
        Err(e) => {
            tracing::error!(error = %e, "mastodon connect cap failed");
            return fail("internal");
        }
    }
    let limits = match app.connectors.mastodon.instance(&host).await {
        Ok(limits) => limits,
        Err(e) => return fail(e.code()),
    };
    let client = match client_id(&app, &host).await {
        Ok(id) => id,
        Err(code) => return fail(code),
    };
    let verifier = token::new();
    let challenge = pkce_challenge(&verifier);
    let flow = Flow {
        v: verifier,
        h: host.clone(),
        c: client.clone(),
        l: limits,
    };
    let sealed = seal(&app, &flow);
    let redirect = callback_uri(&app, &host);
    oauth::start_with(&app, Ok(t), (PROVIDER, true), &sealed, |_, state| {
        app.connectors
            .mastodon
            .authorize_url(&host, &client, &redirect, state, &challenge)
    })
    .await
}

fn log(e: &PostError, step: &str) {
    match e {
        PostError::Failed(why) => tracing::warn!(why, step, "mastodon connect failed"),
        PostError::Reconnect | PostError::Denied => {
            tracing::warn!(step, "mastodon server refused the connect")
        }
    }
}

/// The app's secret on `host` for `client`, unsealed; `None` when the app is gone.
async fn client_secret(app: &AppState, host: &str, client: &str) -> Result<Option<String>, DbErr> {
    let row = app
        .db
        .query_one_raw(stmt(
            "SELECT client_secret FROM mastodon_apps WHERE host = $1 AND client_id = $2",
            vec![host.into(), client.into()],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let sealed: Vec<u8> = row.try_get("", "client_secret")?;
    Ok(app
        .cipher
        .decrypt(&sealed)
        .and_then(|b| String::from_utf8(b).ok()))
}

/// `GET /connect/mastodon/callback/{host}`: the server sends the browser here with `code` and
/// `state`, or with `error` when the user said no.
pub async fn callback(
    State(app): State<AppState>,
    Path(host): Path<String>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let how = (PROVIDER, true);
    let (team_id, user_id, code, sealed) = match oauth::finish_with(&app, &headers, q, how).await {
        Ok(found) => found,
        Err(landing) => return *landing,
    };
    let fail = |code| {
        oauth::landed(
            &app,
            PROVIDER,
            &[("connect_error", code), ("provider", PROVIDER)],
        )
    };
    // An attempt whose sealed part cannot be read cannot finish.
    let Some(flow) = unseal(&app, &sealed) else {
        return fail("expired");
    };
    // The code came from `host`; it goes to no other server.
    if host != flow.h {
        tracing::warn!("mastodon callback of another server refused");
        return fail("expired");
    }
    let secret = match client_secret(&app, &flow.h, &flow.c).await {
        Ok(Some(secret)) => secret,
        Ok(None) => return fail("expired"),
        Err(e) => {
            tracing::error!(error = %e, "mastodon app read failed");
            return fail("internal");
        }
    };
    let redirect = callback_uri(&app, &flow.h);
    let exchanged = app
        .connectors
        .mastodon
        .exchange(&flow.h, (&flow.c, &secret), (&code, &flow.v), &redirect)
        .await;
    let token = match exchanged {
        Ok(token) => token,
        Err(PostError::Reconnect) => {
            // The server no longer knows the app: the next connect registers it again.
            tracing::warn!("mastodon server no longer knows the app");
            let forget = app
                .db
                .execute_raw(stmt(
                    "DELETE FROM mastodon_apps WHERE host = $1 AND client_id = $2",
                    vec![flow.h.clone().into(), flow.c.clone().into()],
                ))
                .await;
            if let Err(e) = forget {
                tracing::error!(error = %e, "mastodon app delete failed");
            }
            return fail("mastodon_failed");
        }
        Err(PostError::Denied) => return fail("missing_scopes"),
        Err(e) => {
            log(&e, "token swap");
            return fail("mastodon_failed");
        }
    };
    let me = match app.connectors.mastodon.verify(&flow.h, &token).await {
        Ok(me) => me,
        Err(e) => {
            log(&e, "profile");
            return fail("mastodon_failed");
        }
    };
    let now = Utc::now().fixed_offset();
    let new_id = Uuid::now_v7();
    let meta = serde_json::json!({
        "host": flow.h,
        "limits": flow.l,
        "limits_at": now.to_rfc3339(),
    });
    let row = NewAccount {
        id: new_id,
        team_id,
        provider: PROVIDER.into(),
        external_id: format!("{}@{}", me.id, flow.h),
        handle: Some(format!("@{}@{}", me.username, flow.h)),
        display_name: me.display_name,
        avatar_url: me.avatar_url,
        access_token: app.cipher.encrypt(token.as_bytes()),
        token_expires_at: None,
        meta,
        dm_access: false,
        created_by: Some(user_id),
    };
    // A reconnect keeps the row and takes the new token and profile, and clears the flag.
    let refresh = [
        AccountColumn::Handle,
        AccountColumn::DisplayName,
        AccountColumn::AvatarUrl,
        AccountColumn::AccessToken,
        AccountColumn::Meta,
        AccountColumn::UpdatedAt,
    ];
    if let Err(e) = save_account(&app, (team_id, new_id), row, refresh).await {
        if crate::services::billing::is_account_limit(&e) {
            return fail("plan_limit");
        }
        tracing::error!(error = %e, "mastodon account save failed");
        return fail("internal");
    }
    oauth::landed(&app, PROVIDER, &[("connected", PROVIDER)])
}

/// Reads again the limits of every server a Mastodon account is connected on (up to 500 a run,
/// the least recently read first, 8 at once, so a run of slow servers stays well inside the
/// idle-in-transaction timeout of the lock) and keeps them on its accounts. A server that does
/// not answer keeps the limits it had and is read at the next run. One instance at a time (0
/// while another holds the lock). Returns how many servers were read.
pub async fn refresh_limits(app: &AppState) -> Result<u64, DbErr> {
    let lock = app.db.begin().await?;
    let row = lock
        .query_one_raw(stmt(
            "SELECT pg_try_advisory_xact_lock($1) AS ok",
            vec![LIMITS_LOCK.into()],
        ))
        .await?;
    let locked: bool = match row {
        Some(r) => r.try_get("", "ok")?,
        None => false,
    };
    if !locked {
        return Ok(0);
    }
    let rows = app
        .db
        .query_all_raw(stmt(
            "SELECT meta->>'host' AS host FROM social_accounts \
             WHERE provider = $1 AND meta->>'host' IS NOT NULL GROUP BY 1 \
             ORDER BY min(meta->>'limits_at') NULLS FIRST, 1 LIMIT $2",
            vec![PROVIDER.into(), REFRESH_BATCH.into()],
        ))
        .await?;
    let mut hosts = Vec::with_capacity(rows.len());
    for row in rows {
        let host: String = row.try_get("", "host")?;
        // Kept hosts were normalised when connected; anything else is not called.
        if mastodon::host(&host).as_deref() == Some(host.as_str()) {
            hosts.push(host);
        }
    }
    let read: Vec<(String, Result<Limits, mastodon::CheckError>)> =
        futures_util::stream::iter(hosts)
            .map(|host| async move {
                let got = app.connectors.mastodon.instance(&host).await;
                (host, got)
            })
            .buffer_unordered(REFRESH_AT_ONCE)
            .collect()
            .await;
    let mut done = 0;
    for (host, got) in read {
        match got {
            Ok(limits) => {
                let limits = serde_json::to_value(limits).unwrap_or_default();
                app.db
                    .execute_raw(stmt(
                        "UPDATE social_accounts SET meta = meta || jsonb_build_object(\
                         'limits', $2::jsonb, 'limits_at', $3::text) \
                         WHERE provider = $4 AND meta->>'host' = $1",
                        vec![
                            host.clone().into(),
                            limits.into(),
                            Utc::now().to_rfc3339().into(),
                            PROVIDER.into(),
                        ],
                    ))
                    .await?;
                done += 1;
            }
            Err(e) => tracing::info!(host, code = e.code(), "mastodon limits not read"),
        }
    }
    lock.commit().await?;
    Ok(done)
}
