//! A team's Google Drive for media (decision 0047): the team switch, the one connection, the
//! short-lived token for Google's Picker and the check of a picked file. All of it needs the
//! server to offer Drive (`team_drive::offered`) and, except the switch and the status, the team
//! to have switched it on.
//!
//! Owners and admins switch it on, connect the Google account (`/connections/drive/redirect`,
//! `/connect/drive/callback`, the shared flow of `services::oauth`) and disconnect it. Every
//! member who can compose may fetch a Picker token and check a file: the connected account's
//! files are the team's, which the web app says before anyone connects or picks. The refresh
//! token stays in the table, sealed; only an hour-long access token leaves the server, and only
//! to a signed-in browser of the team.
use crate::database::{ConnectionTrait, DbBackend, Statement};
use axum::{
    extract::Query,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::{error, Reply};
use crate::http::requests::team_drive::{DriveFile, DriveSwitch};
use crate::http::resources::team_drive::{DriveFileRef, DrivePicker, DriveStatus};
use crate::http::resources::waitlist::Error;
use crate::services::media_source::{drive::SCOPE, Provider, Ref, SourceError};
use crate::services::oauth::{self, Callback};
use crate::services::team_drive::{self, offered, seal, Row};
use crate::state::AppState;

const PROVIDER: &str = "drive";

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn status_of(app: &AppState, row: Option<Row>, manages: bool) -> DriveStatus {
    let offered = offered(app);
    let row = row.unwrap_or(Row {
        enabled: false,
        connection: None,
        account_email: None,
        connected_at: None,
        broken: false,
    });
    DriveStatus {
        offered,
        enabled: row.enabled,
        connected: row.connection.is_some(),
        needs_reconnect: row.connection.is_some() && row.broken,
        available: offered && row.enabled && row.working().is_some(),
        account_email: row.account_email,
        connected_at: row.connected_at,
        can_manage: manages,
    }
}

/// Whether Google Drive for media is offered, switched on and connected for the team. Every
/// member may read it: the composer needs `available` to show its Google Drive source.
#[utoipa::path(get, path = "/team/media-drive", tag = "media",
    responses((status = 200, body = DriveStatus), (status = 401, body = Error)))]
pub async fn show(State(app): State<AppState>, t: InTeam) -> Response {
    match team_drive::row(&app.db, t.team.id).await {
        Ok(row) => Json(status_of(&app, row, t.role.manages())).into_response(),
        Err(e) => internal(e, "team drive read"),
    }
}

/// Switches Google Drive for media on or off for the team. Owners and admins. Switching on needs
/// the server to offer it (`422 drive_not_offered`). Switching off keeps the connection but
/// stops the composer offering it; posts already scheduled with a file still send it.
#[utoipa::path(put, path = "/team/media-drive", tag = "media", request_body = DriveSwitch,
    responses((status = 200, body = DriveStatus), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
pub async fn set(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<DriveSwitch>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    if body.enabled && !offered(&app) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "drive_not_offered");
    }
    let saved = app
        .db
        .execute_raw(stmt(
            "INSERT INTO team_media_drive (team_id, enabled) VALUES ($1, $2) \
             ON CONFLICT (team_id) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()",
            vec![t.team.id.into(), body.enabled.into()],
        ))
        .await;
    if let Err(e) = saved {
        return internal(e, "team drive switch");
    }
    show(State(app), t).await
}

/// Removes the connection: its token is deleted here, and every post that uses a file of it is
/// warned (`media_warnings`) until the file is picked again. The Google account still lists this
/// app until its owner removes the access in their Google account settings. Owners and admins.
#[utoipa::path(delete, path = "/team/media-drive/connection", tag = "media",
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn disconnect(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let cleared = app
        .db
        .execute_raw(stmt(
            "UPDATE team_media_drive SET connection_id = NULL, google_sub = NULL, \
             account_email = NULL, refresh_token = NULL, connected_by = NULL, \
             connected_at = NULL, broken_at = NULL, updated_at = now() \
             WHERE team_id = $1 AND connection_id IS NOT NULL",
            vec![t.team.id.into()],
        ))
        .await;
    match cleared {
        Ok(r) if r.rows_affected() > 0 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "team drive disconnect"),
    }
}

/// What a member needs to open Google's Picker on the team's account: a short-lived access token
/// and the Picker key and project number. Never the refresh token. `404 drive_unavailable` when
/// Drive is not offered, not switched on, not connected or broken. Browser sessions only.
#[utoipa::path(get, path = "/team/media-drive/picker", tag = "media",
    responses((status = 200, body = DrivePicker), (status = 401, body = Error),
        (status = 404, body = Error), (status = 429, body = Error), (status = 502, body = Error)))]
pub async fn picker(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    let Some((api_key, app_id)) = app.settings.drive_picker() else {
        return reply(StatusCode::NOT_FOUND, "drive_unavailable");
    };
    let connection = match team_drive::available(&app, t.team.id).await {
        Ok(Some(c)) => c,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "drive_unavailable"),
        Err(e) => return internal(e, "team drive read"),
    };
    if !app.limiters.upload.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(source) = app.media.sources.get(Provider::Drive) else {
        return reply(StatusCode::NOT_FOUND, "drive_unavailable");
    };
    match source.picker_token(t.team.id, connection).await {
        Ok(token) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(DrivePicker {
                access_token: token.access_token,
                expires_in: token.expires_in,
                api_key,
                app_id,
            }),
        )
            .into_response(),
        // The token was refused for good: the connection is broken (the source marked it).
        Err(SourceError::Gone) => reply(StatusCode::NOT_FOUND, "drive_unavailable"),
        Err(_) => reply(StatusCode::BAD_GATEWAY, "drive_unreachable"),
    }
}

/// Checks a file the person picked and gives the address to put in a post's `media`: the file
/// must be an MP4 or MOV video of known size that Drive serves in parts. `422
/// media_source_unreadable` with a plain `detail` when it cannot be used. Browser sessions only.
#[utoipa::path(post, path = "/team/media-drive/files", tag = "media", request_body = DriveFile,
    responses((status = 200, body = DriveFileRef), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn resolve(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<DriveFile>,
) -> Response {
    let file_id = body.file_id.trim();
    if !Provider::Drive.valid_id(file_id) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_file");
    }
    let connection = match team_drive::available(&app, t.team.id).await {
        Ok(Some(c)) => c,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "drive_unavailable"),
        Err(e) => return internal(e, "team drive read"),
    };
    if !app.limiters.upload.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(source) = app.media.sources.get(Provider::Drive) else {
        return reply(StatusCode::NOT_FOUND, "drive_unavailable");
    };
    let file = Ref {
        provider: Provider::Drive,
        connection,
        file_id: file_id.to_owned(),
    };
    let Some(url) = app.media.remote_url(&file) else {
        return internal("no media links", "team drive file");
    };
    match source.describe(t.team.id, &file).await {
        Ok(f) => Json(DriveFileRef {
            url,
            file_id: file.file_id,
            size: f.size,
            content_type: f.content_type.to_owned(),
            duration_ms: f.duration_ms,
        })
        .into_response(),
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": "media_source_unreadable",
                "detail": e.message(Provider::Drive),
            })),
        )
            .into_response(),
    }
}

/// `GET /connections/drive/redirect`: owners and admins of the current team, when Drive is
/// offered and switched on for the team.
pub async fn start(State(app): State<AppState>, t: Result<InTeam, Reply>) -> Response {
    // Not offered at all is `not_configured`, which `oauth::start` says first.
    if let (true, Ok(found)) = (offered(&app), &t) {
        match team_drive::row(&app.db, found.team.id).await {
            Ok(Some(r)) if r.enabled => {}
            Ok(_) => return oauth::back_failed(&app, PROVIDER, "drive_off"),
            Err(e) => {
                tracing::error!(error = %e, "team drive read failed");
                return oauth::back_failed(&app, PROVIDER, "internal");
            }
        }
    }
    let how = (PROVIDER, offered(&app));
    oauth::start(&app, t, how, |uri, state| {
        app.connectors.youtube.authorize_url_for(SCOPE, uri, state)
    })
    .await
}

/// `GET /connect/drive/callback` (registered with Google, fixed): swaps the code, checks that
/// the account granted `drive.file` and a refresh token came, asks Drive whose account it is and
/// keeps the connection for the team. The same Google account again keeps the connection's id
/// (so posts that use its files work again); another account gets a new one.
pub async fn callback(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let how = (PROVIDER, offered(&app));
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
    match team_drive::row(&app.db, team_id).await {
        Ok(Some(r)) if r.enabled => {}
        Ok(_) => return fail("drive_off"),
        Err(e) => {
            tracing::error!(error = %e, "team drive read failed");
            return fail("internal");
        }
    }
    let exchanged = app
        .connectors
        .youtube
        .exchange(&code, &oauth::redirect_uri(&app, PROVIDER))
        .await;
    let token = match exchanged {
        Ok(t) => t,
        Err(_) => {
            tracing::warn!("drive code swap failed");
            return fail("drive_failed");
        }
    };
    // Granular consent lets the person untick the file access; without it nothing can be read.
    let granted = token.scope.as_deref().unwrap_or_default();
    if !granted.split(' ').any(|s| s == SCOPE) {
        return fail("missing_scopes");
    }
    let Some(refresh) = token.refresh_token.clone() else {
        tracing::warn!("drive sent no refresh token");
        return fail("drive_failed");
    };
    let Some(source) = app.media.sources.get(Provider::Drive) else {
        return fail("not_configured");
    };
    let account = match source.account(&token.access_token).await {
        Ok(a) => a,
        Err(_) => return fail("drive_failed"),
    };
    let saved = app
        .db
        .execute_raw(stmt(
            "INSERT INTO team_media_drive (team_id, enabled, connection_id, google_sub, \
             account_email, refresh_token, connected_by, connected_at, broken_at) \
             VALUES ($1, true, $2, $3, $4, $5, $6, now(), NULL) \
             ON CONFLICT (team_id) DO UPDATE SET \
             connection_id = CASE WHEN team_media_drive.google_sub = EXCLUDED.google_sub \
               AND team_media_drive.connection_id IS NOT NULL \
               THEN team_media_drive.connection_id ELSE EXCLUDED.connection_id END, \
             google_sub = EXCLUDED.google_sub, account_email = EXCLUDED.account_email, \
             refresh_token = EXCLUDED.refresh_token, connected_by = EXCLUDED.connected_by, \
             connected_at = now(), broken_at = NULL, updated_at = now()",
            vec![
                team_id.into(),
                Uuid::now_v7().into(),
                account.id.into(),
                account.email.into(),
                seal(&app.cipher, &refresh).into(),
                user_id.into(),
            ],
        ))
        .await;
    if let Err(e) = saved {
        tracing::error!(error = %e, "team drive connection save failed");
        return fail("internal");
    }
    oauth::landed(&app, PROVIDER, &[("connected", PROVIDER)])
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(show, set, disconnect, picker, resolve))]
pub struct Doc;
