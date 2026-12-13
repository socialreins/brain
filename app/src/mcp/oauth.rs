//! OAuth for `/mcp` (the MCP authorization spec: OAuth 2.1, public clients, PKCE). An MCP client
//! such as Claude or ChatGPT reads `resource_metadata` from the 401 of `/mcp`, finds this server's
//! metadata, registers itself (RFC 7591), sends the person to the web app's consent page and trades
//! the code it gets back for a token. That token is an ordinary API token named after the client,
//! so it has the same bearer path, limits and revocation (Settings, API tokens) as a pasted one;
//! the consent page picks the team and whether it can only read. Codes live 10 minutes, are stored
//! as a hash and used once, and only `S256` challenges are taken. A pasted token works as before.
use axum::{
    extract::{rejection::FormRejection, rejection::JsonRejection, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Form, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::Url;
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde::Deserialize;
use serde_json::{json, Value};
use socialreins_core::{team, token};
use uuid::Uuid;

use crate::{
    controllers::{
        api_tokens,
        auth::{internal, Body, FromWeb},
        review_login,
        teams::InTeam,
    },
    rate_limit::ClientIp,
    state::AppState,
};

/// `read` alone makes a read-only token; `write` (or no scope) a full one.
pub const SCOPES: [&str; 2] = ["read", "write"];
/// How long a code can be traded.
const CODE_MINUTES: i64 = 10;
/// Redirect URIs one client may register.
const MAX_REDIRECTS: usize = 5;
const MAX_URI_CHARS: usize = 2000;
const MAX_STATE_CHARS: usize = 1000;
/// A client registered and never used is forgotten after this many days.
const UNUSED_CLIENT_DAYS: i64 = 7;
/// What the client's name gets in the API token's name: `<client> (MCP)`.
const TOKEN_SUFFIX: &str = " (MCP)";
/// Schemes a redirect can never use: they run code or read local files in the browser.
const BAD_SCHEMES: [&str; 8] = [
    "javascript",
    "data",
    "file",
    "vbscript",
    "blob",
    "about",
    "ws",
    "wss",
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(resource))
        .route("/.well-known/oauth-authorization-server", get(server))
        .route("/oauth/register", post(register))
        .route("/oauth/token", post(exchange))
        .route("/oauth/clients/{id}", get(client))
        .route("/oauth/authorize", post(authorize))
}

/// Where a 401 of `/mcp` points (`WWW-Authenticate: Bearer resource_metadata="..."`).
pub fn resource_metadata_url(brain_url: &str) -> String {
    format!("{brain_url}/.well-known/oauth-protected-resource/mcp")
}

fn resource_of(app: &AppState) -> String {
    format!("{}/mcp", app.brain_url)
}

/// An OAuth error (RFC 6749 section 5.2): `{"error": code, "error_description": text}`.
fn oauth_error(status: StatusCode, code: &str, text: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error": code, "error_description": text})),
    )
        .into_response()
}

/// A refusal to the web app, in the `/v1` shape.
fn refuse(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error": code}))).into_response()
}

/// Protected resource metadata (RFC 9728).
async fn resource(State(app): State<AppState>) -> Json<Value> {
    Json(json!({
        "resource": resource_of(&app),
        "authorization_servers": [app.brain_url],
        "scopes_supported": SCOPES,
        "bearer_methods_supported": ["header"],
        "resource_name": "SocialReins",
        "resource_documentation": format!("{}/docs/cloud/ai", app.web_url),
    }))
}

/// Authorization server metadata (RFC 8414). The consent page is the web app's.
async fn server(State(app): State<AppState>) -> Json<Value> {
    Json(json!({
        "issuer": app.brain_url,
        "authorization_endpoint": format!("{}/oauth/authorize", app.web_url),
        "token_endpoint": format!("{}/oauth/token", app.brain_url),
        "registration_endpoint": format!("{}/oauth/register", app.brain_url),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": SCOPES,
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// Whether `uri` may be a redirect: https, http only to this machine (a desktop client's loopback
/// listener), or an app's own scheme; never a fragment or a scheme that runs in the browser.
pub fn redirect_ok(uri: &str) -> bool {
    if uri.len() > MAX_URI_CHARS {
        return false;
    }
    let Ok(url) = Url::parse(uri) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some_and(|h| !h.is_empty()),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        s => !BAD_SCHEMES.contains(&s),
    }
}

#[derive(Deserialize)]
struct Registration {
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
    token_endpoint_auth_method: Option<String>,
}

/// Dynamic client registration (RFC 7591), public clients only. 20 a minute per network.
async fn register(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    body: Result<Json<Registration>, JsonRejection>,
) -> Response {
    if !app.mcp_oauth_limiter.allow(&app.db, ip).await {
        return oauth_error(
            StatusCode::TOO_MANY_REQUESTS,
            "temporarily_unavailable",
            "Too many registrations; try again in a minute.",
        );
    }
    let Ok(Json(r)) = body else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "The body must be JSON client metadata.",
        );
    };
    if r.token_endpoint_auth_method
        .as_deref()
        .is_some_and(|m| m != "none")
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "Only public clients (token_endpoint_auth_method none) can register.",
        );
    }
    if r.redirect_uris.is_empty()
        || r.redirect_uris.len() > MAX_REDIRECTS
        || !r.redirect_uris.iter().all(|u| redirect_ok(u))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "Give 1 to 5 redirect URIs: https, http to localhost, or an app scheme, without a fragment.",
        );
    }
    let name = r
        .client_name
        .as_deref()
        .and_then(|n| team::name_up_to(n, team::MAX_NAME_CHARS - TOKEN_SUFFIX.len()))
        .unwrap_or_else(|| "MCP client".to_owned());
    let id = Uuid::now_v7();
    let now = chrono::Utc::now();
    let made = async {
        // Old codes and clients nobody used go first, so the tables stay small.
        app.db
            .execute_unprepared(&format!(
                "DELETE FROM oauth_codes WHERE expires_at < now(); \
                 DELETE FROM oauth_clients WHERE last_used_at IS NULL \
                   AND created_at < now() - interval '{UNUSED_CLIENT_DAYS} days'"
            ))
            .await?;
        app.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO oauth_clients (id, name, redirect_uris) VALUES ($1, $2, $3)",
                [
                    id.into(),
                    name.clone().into(),
                    json!(r.redirect_uris).into(),
                ],
            ))
            .await
    };
    if let Err(e) = made.await {
        return internal(e, "mcp oauth register");
    }
    (
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "client_id": id,
            "client_name": name,
            "redirect_uris": r.redirect_uris,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code"],
            "response_types": ["code"],
            "client_id_issued_at": now.timestamp(),
        })),
    )
        .into_response()
}

/// A registered client: its name and redirect URIs.
async fn find_client(
    db: &impl ConnectionTrait,
    id: Uuid,
) -> Result<Option<(String, Vec<String>)>, sea_orm::DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT name, redirect_uris FROM oauth_clients WHERE id = $1",
            [id.into()],
        ))
        .await?;
    Ok(row.and_then(|r| {
        let name: String = r.try_get("", "name").ok()?;
        let uris: Value = r.try_get("", "redirect_uris").ok()?;
        let uris = serde_json::from_value(uris).ok()?;
        Some((name, uris))
    }))
}

#[derive(Deserialize)]
struct ClientQuery {
    redirect_uri: Option<String>,
}

/// What the consent page shows: the client's name, after checking the redirect URI is one it
/// registered. `404 not_found`, `422 invalid_redirect_uri`.
async fn client(
    State(app): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<ClientQuery>,
) -> Response {
    match find_client(&app.db, id).await {
        Ok(Some((name, uris))) => {
            if q.redirect_uri.is_some_and(|u| !uris.contains(&u)) {
                return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_redirect_uri");
            }
            Json(json!({"client_id": id, "name": name})).into_response()
        }
        Ok(None) => refuse(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "mcp oauth client"),
    }
}

#[derive(Deserialize)]
struct Decision {
    client_id: Uuid,
    redirect_uri: String,
    /// `false` sends the person back to the client with `access_denied`.
    allow: bool,
    #[serde(default)]
    code_challenge: String,
    code_challenge_method: Option<String>,
    /// The token can only read.
    #[serde(default)]
    read_only: bool,
    state: Option<String>,
    resource: Option<String>,
}

/// Whether `c` is a PKCE challenge or verifier: 43 to 128 unreserved characters.
fn pkce_ok(c: &str) -> bool {
    (43..=128).contains(&c.len())
        && c.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

/// The consent page's answer, from the web app with the person's session (owners and admins of
/// the team, signed in within the last 10 minutes like making an API token). Answers
/// `{"redirect_to": ...}`, the client's redirect URI with a code or `error=access_denied`, the
/// `state` and `iss`. Refusals: `403 forbidden`, `review_account`, `reauth_required`; `404
/// not_found` (no such client); `422 invalid_redirect_uri`, `invalid_code_challenge`,
/// `invalid_resource`, `invalid_state`.
async fn authorize(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(d): Body<Decision>,
) -> Response {
    let client = match find_client(&app.db, d.client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "mcp oauth authorize"),
    };
    if !client.1.contains(&d.redirect_uri) {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_redirect_uri");
    }
    if d.state.as_ref().is_some_and(|s| s.len() > MAX_STATE_CHARS) {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_state");
    }
    let Ok(mut to) = Url::parse(&d.redirect_uri) else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_redirect_uri");
    };
    let back = |to: &mut Url, pairs: &[(&str, &str)]| {
        let mut q = to.query_pairs_mut();
        for (k, v) in pairs {
            q.append_pair(k, v);
        }
        if let Some(s) = &d.state {
            q.append_pair("state", s);
        }
        q.append_pair("iss", &app.brain_url);
    };
    if !d.allow {
        back(&mut to, &[("error", "access_denied")]);
        return Json(json!({"redirect_to": to.as_str()})).into_response();
    }
    if !t.role.manages() {
        return refuse(StatusCode::FORBIDDEN, "forbidden");
    }
    if review_login::is_demo_email(&t.current.0.email) {
        return refuse(StatusCode::FORBIDDEN, "review_account");
    }
    if !t.current.recent() {
        return refuse(StatusCode::FORBIDDEN, "reauth_required");
    }
    if d.code_challenge_method.as_deref() != Some("S256") || !pkce_ok(&d.code_challenge) {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_code_challenge");
    }
    let resource = resource_of(&app);
    if d.resource
        .as_deref()
        .is_some_and(|r| r.trim_end_matches('/') != resource && r != app.brain_url)
    {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_resource");
    }
    let code = token::new();
    let stored = app
        .db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO oauth_codes \
               (code_hash, client_id, team_id, user_id, redirect_uri, code_challenge, read_only, \
                expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now() + make_interval(mins => $8))",
            [
                token::hash(&code).into(),
                d.client_id.into(),
                t.team.id.into(),
                t.current.0.id.into(),
                d.redirect_uri.clone().into(),
                d.code_challenge.clone().into(),
                d.read_only.into(),
                (CODE_MINUTES as i32).into(),
            ],
        ))
        .await;
    if let Err(e) = stored {
        return internal(e, "mcp oauth code");
    }
    back(&mut to, &[("code", &code)]);
    Json(json!({"redirect_to": to.as_str()})).into_response()
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<Uuid>,
    code_verifier: Option<String>,
}

/// The token endpoint: an `authorization_code` grant with its PKCE verifier becomes an API token
/// of the team the person picked, named `<client> (MCP)`, read-only when they chose so.
async fn exchange(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    form: Result<Form<TokenForm>, FormRejection>,
) -> Response {
    if !app.mcp_oauth_limiter.allow(&app.db, ip).await {
        return oauth_error(
            StatusCode::TOO_MANY_REQUESTS,
            "temporarily_unavailable",
            "Too many requests; try again in a minute.",
        );
    }
    let Ok(Form(f)) = form else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Send a form-encoded token request.",
        );
    };
    if f.grant_type != "authorization_code" {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "Only authorization_code is supported.",
        );
    }
    let (Some(code), Some(redirect_uri), Some(client_id), Some(verifier)) =
        (f.code, f.redirect_uri, f.client_id, f.code_verifier)
    else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code, redirect_uri, client_id and code_verifier are required.",
        );
    };
    let bad = || {
        oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "The code is unknown, used, expired or not for this client.",
        )
    };
    // Taken out of the table here, so a code works once even when two requests race.
    let row = app
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM oauth_codes WHERE code_hash = $1 \
             RETURNING client_id, team_id, user_id, redirect_uri, code_challenge, read_only, \
               expires_at > now() AS live",
            [token::hash(&code).into()],
        ))
        .await;
    let row = match row {
        Ok(Some(r)) => r,
        Ok(None) => return bad(),
        Err(e) => return internal(e, "mcp oauth exchange"),
    };
    let got = (|| {
        Some((
            row.try_get::<Uuid>("", "client_id").ok()?,
            row.try_get::<Uuid>("", "team_id").ok()?,
            row.try_get::<Uuid>("", "user_id").ok()?,
            row.try_get::<String>("", "redirect_uri").ok()?,
            row.try_get::<String>("", "code_challenge").ok()?,
            row.try_get::<bool>("", "read_only").ok()?,
            row.try_get::<bool>("", "live").ok()?,
        ))
    })();
    let Some((client, team_id, user_id, sent_to, challenge, read_only, live)) = got else {
        return bad();
    };
    let proof = URL_SAFE_NO_PAD.encode(token::sha256(verifier.as_bytes()));
    if !live
        || client != client_id
        || sent_to != redirect_uri
        || !pkce_ok(&verifier)
        || !token::same(&proof, &challenge)
    {
        return bad();
    }
    let name = match app
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE oauth_clients SET last_used_at = now() WHERE id = $1 RETURNING name",
            [client.into()],
        ))
        .await
    {
        Ok(Some(r)) => r.try_get::<String>("", "name").unwrap_or_default(),
        Ok(None) => return bad(),
        Err(e) => return internal(e, "mcp oauth client use"),
    };
    let name = format!("{name}{TOKEN_SUFFIX}");
    match api_tokens::mint(&app.db, team_id, user_id, name, None, read_only, None).await {
        Ok(Ok((_, secret))) => (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::PRAGMA, "no-cache"),
            ],
            Json(json!({
                "access_token": secret,
                "token_type": "Bearer",
                "scope": if read_only { "read" } else { "read write" },
            })),
        )
            .into_response(),
        Ok(Err(res)) if res.status() == StatusCode::CONFLICT => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "The team has the most live API tokens it can; revoke one under Settings, API tokens.",
        ),
        Ok(Err(_)) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "The person who approved is no longer an owner or admin of the team.",
        ),
        Err(e) => internal(e, "mcp oauth token"),
    }
}

/// The routes of this file that Laravel's router answers (`controllers::table`).
pub fn table() -> Vec<crate::controllers::table::Route> {
    use crate::controllers::table::{Route, PLAIN};
    vec![
        Route::get("/.well-known/oauth-protected-resource", PLAIN, resource),
        Route::get("/.well-known/oauth-protected-resource/mcp", PLAIN, resource),
        Route::get("/.well-known/oauth-authorization-server", PLAIN, server),
        Route::post("/oauth/register", PLAIN, register),
        Route::post("/oauth/token", PLAIN, exchange),
        Route::get("/oauth/clients/{id}", PLAIN, client),
        Route::post("/oauth/authorize", PLAIN, authorize),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_are_https_loopback_or_an_app_scheme() {
        for ok in [
            "https://claude.ai/api/mcp/auth_callback",
            "https://chatgpt.com/connector_platform_oauth_redirect",
            "http://localhost:33418/callback",
            "http://127.0.0.1:6274/oauth/callback",
            "cursor://anysphere.cursor-retrieval/oauth/callback",
        ] {
            assert!(redirect_ok(ok), "{ok}");
        }
        for bad in [
            "http://evil.example/cb",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://claude.ai/cb#frag",
            "https://user:pw@claude.ai/cb",
            "not a url",
            "file:///etc/passwd",
        ] {
            assert!(!redirect_ok(bad), "{bad}");
        }
        assert!(!redirect_ok(&format!("https://a.b/{}", "x".repeat(2000))));
    }

    #[test]
    fn pkce_values_are_43_to_128_unreserved_characters() {
        assert!(pkce_ok(&"a".repeat(43)));
        assert!(pkce_ok(&"A-._~1".repeat(10)));
        assert!(!pkce_ok(&"a".repeat(42)));
        assert!(!pkce_ok(&"a".repeat(129)));
        assert!(!pkce_ok(&format!("{}+", "a".repeat(43))));
    }
}
