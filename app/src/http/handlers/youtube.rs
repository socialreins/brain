//! Connect a YouTube channel through the shared OAuth flow (`oauth.rs`):
//! `GET /connections/youtube/redirect`, then `GET /connect/youtube/callback` (path registered
//! with Google, fixed) swaps the code for an access token (an hour) and a refresh token, reads the
//! channel the consent picked and saves it as a `youtube` account in that team's default set. It
//! uses the Google client of sign-in but its own redirect URI, state and cookie, so it never
//! signs anyone in. The refresh token is kept sealed in `meta`; `fresh_token` renews the access
//! token whenever a call is about to be made with one near its end. A disconnect hands the grant
//! back to Google (`revoke`), as YouTube's developer policies ask.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use crate::http::extract::State;
use axum::{extract::Query, http::HeaderMap, response::Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{Duration, Utc};
use uuid::Uuid;

use crate::http::handlers::connections::{save_account, AccountColumn, NewAccount};
use crate::http::handlers::{teams::InTeam, waitlist::Reply};
use crate::services::connectors::{bluesky::PostError, youtube::Token};
use crate::services::oauth::{self, Callback};
use crate::{models::SocialAccount, state::AppState};

const PROVIDER: &str = "youtube";
/// An access token with less than this left is renewed before a call: more than the longest
/// publish (`publish::PUBLISH_LIMIT`), so a video upload starts with a token that outlasts it.
const RENEW_WITHIN: Duration = Duration::minutes(20);

/// `GET /connections/youtube/redirect`: owners and admins of the current team only.
pub async fn start(State(app): State<AppState>, t: Result<InTeam, Reply>) -> Response {
    let how = (PROVIDER, app.connectors.youtube.configured());
    oauth::start(&app, t, how, |uri, state| {
        app.connectors.youtube.authorize_url(uri, state)
    })
    .await
}

fn seal(app: &AppState, refresh_token: &str) -> String {
    URL_SAFE_NO_PAD.encode(app.cipher.encrypt(refresh_token.as_bytes()))
}

/// The refresh token sealed in an account's `meta`.
pub fn unseal(app: &AppState, account: &SocialAccount) -> Option<String> {
    let sealed = account.meta["refresh_token"].as_str()?;
    let bytes = URL_SAFE_NO_PAD.decode(sealed).ok()?;
    String::from_utf8(app.cipher.decrypt(&bytes)?).ok()
}

/// The access token to call YouTube with: the stored one, or, when it ends within 20 minutes
/// (or has no end recorded), a new one from the refresh token, saved before it is used. A
/// refresh token Google refuses, or none, is `Reconnect`. Two calls renewing at once both get a
/// working token; the later save finds the row changed and leaves it.
pub async fn fresh_token(app: &AppState, account: &SocialAccount) -> Result<String, PostError> {
    let stored = app
        .cipher
        .decrypt(&account.access_token)
        .and_then(|b| String::from_utf8(b).ok());
    let live = account
        .token_expires_at
        .is_some_and(|t| crate::models::chrono_of(t) > Utc::now() + RENEW_WITHIN);
    if let (true, Some(token)) = (live, &stored) {
        return Ok(token.clone());
    }
    let Some(refresh) = unseal(app, account) else {
        return Err(crate::services::publish::unopened_refresh(&account.meta));
    };
    let token = app.connectors.youtube.refresh(&refresh).await?;
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE social_accounts SET access_token = $2, \
         token_expires_at = now() + make_interval(secs => $3), updated_at = now() \
         WHERE id = $1 AND access_token = $4",
        [
            account.id.into(),
            app.cipher.encrypt(token.access_token.as_bytes()).into(),
            (token.expires_in as f64).into(),
            account.access_token.clone().into(),
        ],
    );
    // The token is good even when it could not be saved: the next call renews again.
    if let Err(e) = app.db.execute_raw(stmt).await {
        tracing::warn!(error = %e, account = %account.id, "youtube token save failed");
    }
    Ok(token.access_token)
}

/// Longest a disconnect waits for Google to take a grant back.
const REVOKE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The YouTube accounts of `team`, read before the team is deleted so `revoke` can follow.
pub async fn of_team(db: &impl ConnectionTrait, team: Uuid) -> Result<Vec<SocialAccount>, DbErr> {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM social_accounts WHERE team_id = $1 AND provider = 'youtube'",
        [team.into()],
    );
    let rows = db.query_all_raw(stmt).await?;
    rows.iter().map(SocialAccount::from_result).collect()
}

/// After a YouTube account is deleted: ends its grant at Google, unless another team still has
/// the same channel, whose grant is the same one. Google ends everything the person granted this
/// Google client, so their Drive for media, if it is the same Google account, asks for a
/// reconnect. Best effort: the tokens are deleted here either way, and a failure is only logged.
pub async fn revoke(app: &AppState, gone: &SocialAccount) {
    if gone.provider != PROVIDER {
        return;
    }
    let stored = || {
        let bytes = app.cipher.decrypt(&gone.access_token)?;
        String::from_utf8(bytes).ok()
    };
    let Some(token) = unseal(app, gone).or_else(stored) else {
        return;
    };
    let used = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT EXISTS (SELECT 1 FROM social_accounts WHERE provider = 'youtube' \
         AND external_id = $1) AS used",
        [gone.external_id.clone().into()],
    );
    match app.db.query_one_raw(used).await {
        Ok(Some(r)) if r.try_get::<bool>("", "used").is_ok_and(|used| !used) => {}
        Ok(_) => return,
        Err(e) => return tracing::warn!(error = %e, "youtube channel use check failed"),
    }
    match tokio::time::timeout(REVOKE_WAIT, app.connectors.youtube.revoke(&token)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = ?e, "youtube grant not revoked"),
        Err(_) => tracing::warn!("youtube grant revoke timed out"),
    }
}

/// What the callback needs of Google: the tokens and the channel, or the error code to land with.
async fn fetch(
    app: &AppState,
    code: &str,
) -> Result<(Token, String, crate::services::connectors::youtube::Channel), &'static str> {
    let exchanged = app
        .connectors
        .youtube
        .exchange(code, &oauth::redirect_uri(app, PROVIDER))
        .await;
    let token = match exchanged {
        Ok(t) => t,
        Err(e) => {
            log(&e, "token swap");
            return Err("youtube_failed");
        }
    };
    // Granular consent lets the user untick scopes; without all three, publishing or taking
    // down would fail later, so nothing is saved.
    if !token.has_all_scopes() {
        tracing::warn!("youtube consent lacked a needed scope");
        return Err("missing_scopes");
    }
    // `prompt=consent` always brings one; without it the account could not be renewed.
    let Some(refresh) = token.refresh_token.clone() else {
        tracing::warn!("youtube sent no refresh token");
        return Err("youtube_failed");
    };
    match app.connectors.youtube.channel(&token.access_token).await {
        Ok(Some(channel)) => Ok((token, refresh, channel)),
        Ok(None) => Err("no_channel"),
        Err(e) => {
            log(&e, "channel lookup");
            Err("youtube_failed")
        }
    }
}

fn log(e: &PostError, step: &str) {
    match e {
        PostError::Failed(why) => tracing::warn!(why, step, "youtube connect failed"),
        PostError::Reconnect | PostError::Denied => {
            tracing::warn!(step, "youtube refused the connect")
        }
    }
}

/// `GET /connect/youtube/callback`: Google sends the browser here with `code` and `state`, or
/// with `error` when the user said no.
pub async fn callback(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let how = (PROVIDER, app.connectors.youtube.configured());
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
    let (token, refresh, channel) = match fetch(&app, &code).await {
        Ok(found) => found,
        Err(code) => return fail(code),
    };
    let now = Utc::now().fixed_offset();
    let new_id = Uuid::now_v7();
    let row = NewAccount {
        id: new_id,
        team_id,
        provider: PROVIDER.into(),
        external_id: channel.id,
        handle: channel.handle,
        display_name: channel.title,
        avatar_url: channel.thumbnail,
        access_token: app.cipher.encrypt(token.access_token.as_bytes()),
        token_expires_at: Some(now + Duration::seconds(token.expires_in)),
        meta: serde_json::json!({ "refresh_token": seal(&app, &refresh), "scope": token.scope,
            "profile_at": now.to_rfc3339() }),
        dm_access: false,
        created_by: Some(user_id),
    };
    // A reconnect keeps the row and takes the new tokens and profile.
    let refresh = [
        AccountColumn::Handle,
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
        tracing::error!(error = %e, "youtube account save failed");
        return fail("internal");
    }
    oauth::landed(&app, PROVIDER, &[("connected", PROVIDER)])
}
