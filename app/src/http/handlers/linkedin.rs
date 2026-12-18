//! Connect a LinkedIn profile through the shared OAuth flow (`oauth.rs`):
//! `GET /connections/linkedin/redirect`, then `GET /connect/linkedin/callback` (path registered
//! with LinkedIn, fixed) swaps the code for a token (about 60 days), reads the member's OpenID
//! profile and saves it as a `linkedin` account in that team's default set. A refresh token, which
//! only partner apps get, is kept sealed in `meta`; without one the account shows as expired
//! after its 60 days and the member signs in again.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, TransactionTrait};
use axum::{extract::Query, http::HeaderMap, response::Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{Duration, Utc};
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::connections::{save_account, AccountColumn, NewAccount};
use crate::http::handlers::{teams::InTeam, waitlist::Reply};
use crate::services::connectors::{
    bluesky::PostError,
    linkedin::{Page, Token},
};
use crate::services::oauth::{self, Callback};
use crate::state::AppState;

const PROVIDER: &str = "linkedin";
/// Advisory lock key held by the instance refreshing tokens.
const REFRESH_LOCK: i64 = 0x004c_4b44_5245_4652;

/// `GET /connections/linkedin/redirect`: owners and admins of the current team only.
pub async fn start(State(app): State<AppState>, t: Result<InTeam, Reply>) -> Response {
    let how = (PROVIDER, app.connectors.linkedin.configured());
    oauth::start(&app, t, how, |uri, state| {
        app.connectors.linkedin.authorize_url(uri, state)
    })
    .await
}

/// The `meta` of a profile account: its scopes and refresh token, the refresh token sealed with
/// `ENCRYPTION_KEY`.
fn meta_of(app: &AppState, token: &Token) -> serde_json::Value {
    // The scopes LinkedIn says it granted: `linkedin_inbox::capability` reads them.
    let mut meta = match &token.scope {
        Some(s) => {
            serde_json::json!({ "scopes": s.split([' ', ',']).filter(|s| !s.is_empty()).collect::<Vec<_>>() })
        }
        None => serde_json::json!({}),
    };
    if let Some(r) = &token.refresh_token {
        meta["refresh_token"] = URL_SAFE_NO_PAD
            .encode(app.cipher.encrypt(r.as_bytes()))
            .into();
    }
    meta
}

/// The `meta` of a Page account: the profile fields plus the Page's URN, which makes the account
/// a Page (`linkedin_inbox::organization`) so it publishes and answers comments as that Page.
fn page_meta(app: &AppState, token: &Token, page: &Page) -> serde_json::Value {
    let mut meta = meta_of(app, token);
    meta["organization"] = serde_json::json!(page.urn);
    if let Some(v) = &page.vanity {
        meta["vanity"] = serde_json::json!(v);
    }
    meta
}

/// The scopes in LinkedIn's token answer. Empty when LinkedIn named none.
fn scopes_of(token: &Token) -> Vec<String> {
    token
        .scope
        .as_deref()
        .map(|s| {
            s.split([' ', ','])
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /connect/linkedin/callback`: LinkedIn sends the browser here with `code` and `state`, or
/// with `error` when the user said no.
pub async fn callback(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let how = (PROVIDER, app.connectors.linkedin.configured());
    let (team_id, user_id, code) = match oauth::finish(&app, &headers, q, how).await {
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
    let fetched = async {
        let token = app
            .connectors
            .linkedin
            .exchange(&code, &oauth::redirect_uri(&app, PROVIDER))
            .await?;
        let me = app.connectors.linkedin.me(&token.access_token).await?;
        Ok::<_, PostError>((token, me))
    };
    let (token, me) = match fetched.await {
        Ok(found) => found,
        Err(PostError::Failed(why)) => {
            tracing::warn!(why, "linkedin connect failed");
            return fail("linkedin_failed");
        }
        Err(PostError::Reconnect | PostError::Denied) => {
            tracing::warn!("linkedin refused the new token");
            return fail("linkedin_failed");
        }
    };
    let now = Utc::now().fixed_offset();
    let new_id = Uuid::now_v7();
    let name = me.name.filter(|n| !n.trim().is_empty());
    let sealed = app.cipher.encrypt(token.access_token.as_bytes());
    let expires_at = Some(now + Duration::seconds(token.expires_in));
    let row = NewAccount {
        id: new_id,
        team_id,
        provider: PROVIDER.into(),
        external_id: me.sub,
        handle: None,
        display_name: name,
        avatar_url: me.picture,
        access_token: sealed.clone(),
        token_expires_at: expires_at,
        meta: meta_of(&app, &token),
        dm_access: false,
        created_by: Some(user_id),
    };
    // A reconnect keeps the row and takes the new token and profile.
    let refresh = [
        AccountColumn::DisplayName,
        AccountColumn::AvatarUrl,
        AccountColumn::AccessToken,
        AccountColumn::TokenExpiresAt,
        AccountColumn::Meta,
        AccountColumn::UpdatedAt,
    ];
    if let Err(e) = save_account(&app, (team_id, new_id), row, refresh).await {
        if crate::services::billing::is_account_limit(&e) {
            return fail("plan_limit");
        }
        tracing::error!(error = %e, "linkedin account save failed");
        return fail("internal");
    }
    // Once LinkedIn approved the Community Management API, the same sign-in also adds every
    // Company Page the member administers as its own account. A reconnect keeps each existing
    // Page's row. A Page the token cannot list leaves the profile connected.
    if app.connectors.linkedin.community_api()
        && scopes_of(&token)
            .iter()
            .any(|s| s == "rw_organization_admin")
    {
        let mut limited = false;
        match app
            .connectors
            .linkedin
            .administered_pages(&token.access_token)
            .await
        {
            Ok(pages) => {
                for page in pages {
                    let page_id = Uuid::now_v7();
                    let row = NewAccount {
                        id: page_id,
                        team_id,
                        provider: PROVIDER.into(),
                        external_id: page.urn.clone(),
                        handle: None,
                        display_name: Some(page.label()),
                        avatar_url: None,
                        access_token: sealed.clone(),
                        token_expires_at: expires_at,
                        meta: page_meta(&app, &token, &page),
                        dm_access: false,
                        created_by: Some(user_id),
                    };
                    if let Err(e) = save_account(&app, (team_id, page_id), row, refresh).await {
                        if crate::services::billing::is_account_limit(&e) {
                            limited = true;
                            break;
                        }
                        tracing::error!(error = %e, "linkedin page account save failed");
                    }
                }
            }
            Err(PostError::Failed(why)) => {
                tracing::warn!(why, "linkedin pages read failed");
            }
            Err(PostError::Reconnect | PostError::Denied) => {
                tracing::warn!("linkedin refused the pages read");
            }
        }
        if limited {
            return fail("plan_limit");
        }
    }
    oauth::landed(&app, PROVIDER, &[("connected", PROVIDER)])
}

/// Renews every LinkedIn token with 14 days or less left (or already expired) for accounts that
/// hold a refresh token. A token changed meanwhile (a reconnect) is left as it is. Returns how
/// many were renewed; a refused refresh is logged and the account waits for a reconnect. One
/// instance at a time (0 while another holds the lock).
pub async fn refresh_tokens(app: &AppState) -> Result<u64, DbErr> {
    let lock = app.db.begin().await?;
    let row = lock
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_try_advisory_xact_lock($1) AS ok",
            [REFRESH_LOCK.into()],
        ))
        .await?;
    let locked: bool = match row {
        Some(r) => r.try_get("", "ok")?,
        None => false,
    };
    if !locked {
        return Ok(0);
    }
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT id, access_token, meta->>'refresh_token' AS refresh FROM social_accounts \
         WHERE provider = $1 AND meta->>'refresh_token' IS NOT NULL \
         AND token_expires_at <= now() + interval '14 days'",
        [PROVIDER.into()],
    );
    let unseal = |s: &[u8]| {
        app.cipher
            .decrypt(s)
            .and_then(|b| String::from_utf8(b).ok())
    };
    let mut done = 0;
    for row in app.db.query_all_raw(stmt).await? {
        let (id, sealed, refresh): (Uuid, Vec<u8>, String) = (
            row.try_get("", "id")?,
            row.try_get("", "access_token")?,
            row.try_get("", "refresh")?,
        );
        let Some(old) = URL_SAFE_NO_PAD
            .decode(&refresh)
            .ok()
            .and_then(|b| unseal(&b))
        else {
            tracing::warn!(account = %id, "linkedin refresh token unreadable");
            continue;
        };
        let token = match app.connectors.linkedin.refresh(&old).await {
            Ok(t) => t,
            Err(PostError::Failed(why)) => {
                tracing::warn!(account = %id, why, "linkedin token refresh failed");
                continue;
            }
            // A missing permission says nothing about the token: no flag.
            Err(PostError::Denied) => {
                tracing::warn!(account = %id, "linkedin denied the token refresh");
                continue;
            }
            Err(PostError::Reconnect) => {
                tracing::warn!(account = %id, "linkedin refused the token refresh");
                crate::jobs::expiry::flag_reconnect(&app.db, id).await;
                continue;
            }
        };
        // LinkedIn may send a new refresh token; else the old one stays.
        let meta = match token.refresh_token {
            Some(_) => meta_of(app, &token),
            None => serde_json::json!({ "refresh_token": refresh }),
        };
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE social_accounts SET access_token = $2, \
             meta = (meta - 'reconnect' - 'expiry_notice') || $5, \
             token_expires_at = now() + make_interval(secs => $3), updated_at = now() \
             WHERE id = $1 AND access_token = $4",
            [
                id.into(),
                app.cipher.encrypt(token.access_token.as_bytes()).into(),
                (token.expires_in as f64).into(),
                sealed.into(),
                meta.into(),
            ],
        );
        done += app.db.execute_raw(stmt).await?.rows_affected();
    }
    lock.commit().await?;
    Ok(done)
}
