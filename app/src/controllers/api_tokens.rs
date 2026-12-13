//! API tokens: bearer secrets owned by a team, for servers such as Content Machine. Owners and
//! admins list, create and revoke them with a session. A token is whole-team or limited to one
//! social set; a set token sees nothing outside its set, answered as `404` like a missing record.
//! A token may also be read-only (alone or with a set): every write it sends is `403
//! read_only_token` (the `Actor` extractor, the idempotency layer and the `/mcp` write tools).
//! `Actor` is the extractor of the few routes that take a token as well as a session.
use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::{header, request::Parts, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use socialreins_core::{
    team::{self, Role},
    token,
};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    auth::{internal, Body, FromWeb},
    teams::{InTeam, Team},
    waitlist::{error, Error},
};
use crate::{
    models::{api_tokens, social_sets, teams},
    state::AppState,
};

/// Most live tokens one team holds.
const MAX_LIVE_TOKENS: u64 = 20;
const MAX_EXPIRY_DAYS: i64 = 3650;
/// Characters of random secret after the `sr_{team|set}_live_` prefix.
const SECRET_CHARS: usize = 48;
/// Random characters kept in `prefix_hint` after the type prefix, to tell tokens apart.
const HINT_CHARS: usize = 4;

#[derive(Serialize, ToSchema)]
pub struct ApiToken {
    pub id: Uuid,
    pub name: String,
    /// The set the token is limited to; `null` for a whole-team token.
    pub social_set_id: Option<Uuid>,
    /// The start of the secret, e.g. `sr_set_live_a1b2`, to tell tokens apart.
    pub prefix_hint: String,
    pub created_by: Option<Uuid>,
    pub last_used_at: Option<DateTime<FixedOffset>>,
    pub expires_at: Option<DateTime<FixedOffset>>,
    pub created_at: DateTime<FixedOffset>,
    /// Reads only: any `POST`, `PUT`, `PATCH` or `DELETE` (and any `/mcp` write tool) is
    /// `403 read_only_token`.
    pub read_only: bool,
}

#[derive(Serialize, ToSchema)]
pub struct NewTokenReply {
    pub token: ApiToken,
    /// The bearer secret. Shown once, never again.
    pub secret: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewToken {
    /// 1 to 60 characters after trimming.
    pub name: String,
    /// A live set of the current team; absent or `null` for a whole-team token.
    pub social_set_id: Option<Uuid>,
    /// 1 to 3650; absent or `null`: never expires.
    pub expires_in_days: Option<i64>,
    /// `true`: the token can only read (see `ApiToken.read_only`). Default `false`.
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Serialize, ToSchema)]
pub struct SetRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct Me {
    /// The team; a token acts as `admin`.
    pub team: Team,
    /// The set a token is limited to.
    pub social_set: Option<SetRef>,
    /// The token's name; `null` for a session.
    pub token_name: Option<String>,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

/// The answer to a write sent with a read-only token.
pub fn read_only_token() -> Response {
    reply(StatusCode::FORBIDDEN, "read_only_token")
}

/// The refusal of a set-scoped token where a route is the team's, not a set's (the media
/// library, snippets and uploads, which every set shares): `403 team_token_required`. A
/// session and a whole-team token pass, so `None` is the answer for them.
pub fn refuses_set_token(a: &Actor) -> Option<Response> {
    a.set_id()
        .map(|_| reply(StatusCode::FORBIDDEN, "team_token_required"))
}

fn invalid_token() -> Response {
    reply(StatusCode::UNAUTHORIZED, "invalid_token")
}

fn token_json(t: api_tokens::Model) -> ApiToken {
    ApiToken {
        id: t.id,
        name: t.name,
        social_set_id: t.social_set_id,
        prefix_hint: t.prefix_hint,
        created_by: t.created_by,
        last_used_at: t.last_used_at,
        expires_at: t.expires_at,
        created_at: t.created_at,
        read_only: t.read_only,
    }
}

/// Not revoked and not expired.
fn live() -> Condition {
    Condition::all()
        .add(api_tokens::Column::RevokedAt.is_null())
        .add(
            Condition::any()
                .add(api_tokens::Column::ExpiresAt.is_null())
                .add(api_tokens::Column::ExpiresAt.gt(Utc::now().fixed_offset())),
        )
}

/// Who calls a token-capable route: a signed-in user in their current team (as `InTeam`), or an
/// API token, which acts as an admin of its team. A request with an `Authorization` header is
/// judged by that header alone, never by a cookie. Session writes need the web origin
/// (`FromWeb`); token requests carry no cookie, so they skip it.
#[derive(Clone)]
pub struct Actor {
    pub team: teams::Model,
    pub role: Role,
    /// The signed-in user; `None` for a token.
    pub user_id: Option<Uuid>,
    pub token: Option<api_tokens::Model>,
}

impl Actor {
    /// The one set a set token is limited to.
    pub fn set_id(&self) -> Option<Uuid> {
        self.token.as_ref().and_then(|t| t.social_set_id)
    }

    /// Whether the caller is a read-only token.
    pub fn read_only(&self) -> bool {
        self.token.as_ref().is_some_and(|t| t.read_only)
    }

    /// The key of per-caller rate limits: the user, or the token.
    pub fn key(&self) -> Uuid {
        match (&self.token, self.user_id) {
            (Some(t), _) => t.id,
            (None, Some(u)) => u,
            (None, None) => self.team.id,
        }
    }
}

/// `?validate_only=true` on `POST /posts` and `POST /post-groups`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ValidateOnly {
    /// `true`: check the request and create nothing. `200` with a `Validation` listing every
    /// problem the create would refuse (all of them, per platform), by the create's own code.
    /// A read-only token may send it; an `Idempotency-Key` is ignored. Anything but `true` or
    /// `false` is `422 invalid_query`.
    #[serde(default)]
    pub validate_only: bool,
}

/// The `validate_only` of a request's query; `None` when the query cannot be read. The routes,
/// the `Actor` extractor and the idempotency layer all ask here, so they cannot disagree on
/// whether a request writes.
pub fn validate_only(uri: &Uri) -> Option<bool> {
    let q = Query::<ValidateOnly>::try_from_uri(uri).ok()?;
    Some(q.0.validate_only)
}

/// Whether the request is a create that only validates, so it writes nothing: `POST /posts` or
/// `POST /post-groups` with `?validate_only=true`.
pub fn validates_only(method: &Method, uri: &Uri) -> bool {
    let path = uri.path();
    let path = path.strip_prefix("/v1").unwrap_or(path);
    method == Method::POST
        && matches!(path, "/posts" | "/post-groups")
        && validate_only(uri) == Some(true)
}

/// The secret of an `Authorization: Bearer sr_...` header; `None` for any other value.
pub fn bearer_secret(auth: &HeaderValue) -> Option<&str> {
    auth.to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| s.starts_with("sr_"))
}

/// The live (not revoked, not expired) token with this secret.
pub async fn find_live(
    app: &AppState,
    secret: &str,
) -> Result<Option<api_tokens::Model>, sea_orm::DbErr> {
    api_tokens::Entity::find()
        .filter(api_tokens::Column::TokenHash.eq(token::hash(secret)))
        .filter(live())
        .one(&app.db)
        .await
}

/// Counts one request against the token's per-minute limit; the `429` once it is over.
pub async fn limited(app: &AppState, token: Uuid) -> Option<Response> {
    let wait = app.api_token_limiter.wait(&app.db, token).await?;
    let mut res = reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    let secs = HeaderValue::from(wait.as_secs().max(1));
    res.headers_mut().insert(header::RETRY_AFTER, secs);
    Some(res)
}

impl Actor {
    /// The token of an `Authorization` header (absent: `401 invalid_token`), counted against
    /// its per-minute limit. `/v1` and `/mcp` both resolve tokens here.
    pub async fn from_bearer(
        app: &AppState,
        auth: Option<&HeaderValue>,
    ) -> Result<Self, Box<Response>> {
        let resolved = async {
            let secret = auth.and_then(bearer_secret).ok_or_else(invalid_token)?;
            let found = find_live(app, secret)
                .await
                .map_err(|e| internal(e, "api token lookup"))?;
            let row = found.ok_or_else(invalid_token)?;
            if let Some(res) = limited(app, row.id).await {
                return Err(res);
            }
            let team = teams::Entity::find_by_id(row.team_id)
                .one(&app.db)
                .await
                .map_err(|e| internal(e, "api token team"))?
                .ok_or_else(invalid_token)?;
            touch(app, &row).await;
            Ok::<_, Response>(Self {
                team,
                role: Role::Admin,
                user_id: None,
                token: Some(row),
            })
        };
        resolved.await.map_err(Box::new)
    }
}

impl FromRequestParts<AppState> for Actor {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, Response> {
        if let Some(auth) = parts.headers.get(header::AUTHORIZATION) {
            let a = Self::from_bearer(app, Some(auth)).await.map_err(|r| *r)?;
            let writes = !parts.method.is_safe() && !validates_only(&parts.method, &parts.uri);
            if a.read_only() && writes {
                return Err(read_only_token());
            }
            return Ok(a);
        }
        if !parts.method.is_safe() {
            FromWeb::from_request_parts(parts, app)
                .await
                .map_err(IntoResponse::into_response)?;
        }
        let t = InTeam::from_request_parts(parts, app)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(Self {
            team: t.team,
            role: t.role,
            user_id: Some(t.current.0.id),
            token: None,
        })
    }
}

/// Records a token's use, at most once a minute; the filter keeps concurrent requests to one
/// write. A failure is logged, not answered: it only costs a stale `last_used_at`.
async fn touch(app: &AppState, row: &api_tokens::Model) {
    let now = Utc::now().fixed_offset();
    let stale = now - Duration::minutes(1);
    if row.last_used_at.is_some_and(|t| t >= stale) {
        return;
    }
    let touched = api_tokens::Entity::update_many()
        .col_expr(api_tokens::Column::LastUsedAt, now.into())
        .filter(api_tokens::Column::Id.eq(row.id))
        .filter(
            Condition::any()
                .add(api_tokens::Column::LastUsedAt.is_null())
                .add(api_tokens::Column::LastUsedAt.lt(stale)),
        )
        .exec(&app.db)
        .await;
    if let Err(e) = touched {
        tracing::warn!(error = %e, token = %row.id, "api token last_used_at not saved");
    }
}

/// The caller's team, and for a token its set and name.
#[utoipa::path(get, path = "/me", tag = "api-tokens",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Me), (status = 401, body = Error),
        (status = 429, body = Error)))]
pub async fn me(State(app): State<AppState>, a: Actor) -> Response {
    let set = match a.set_id() {
        Some(id) => match social_sets::Entity::find_by_id(id).one(&app.db).await {
            Ok(s) => s.map(|s| SetRef {
                id: s.id,
                name: s.name,
            }),
            Err(e) => return internal(e, "api token set"),
        },
        None => None,
    };
    Json(Me {
        team: super::teams::team_json(&a.team, a.role),
        social_set: set,
        token_name: a.token.map(|t| t.name),
    })
    .into_response()
}

/// The current team's live API tokens, newest first, without their secrets. Owners and admins.
#[utoipa::path(get, path = "/api-tokens", tag = "api-tokens",
    responses((status = 200, body = [ApiToken]), (status = 401, body = Error),
        (status = 403, body = Error)))]
pub async fn list(State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let rows = api_tokens::Entity::find()
        .filter(api_tokens::Column::TeamId.eq(t.team.id))
        .filter(live())
        .order_by_desc(api_tokens::Column::CreatedAt)
        .order_by_desc(api_tokens::Column::Id)
        .all(&app.db)
        .await;
    match rows {
        Ok(rows) => Json(rows.into_iter().map(token_json).collect::<Vec<_>>()).into_response(),
        Err(e) => internal(e, "api token list"),
    }
}

/// Makes a live token of `team_id` for `user_id` and answers it with its secret. Under the team
/// lock it checks again that the user still manages the team (else `403 forbidden`), that `set`
/// is the team's (else `422 invalid_set`) and the cap of live tokens (else `409
/// too_many_tokens`). `POST /api-tokens` and the MCP OAuth token exchange both make tokens here.
pub(crate) async fn mint(
    db: &sea_orm::DatabaseConnection,
    team_id: Uuid,
    user_id: Uuid,
    name: String,
    set: Option<Uuid>,
    read_only: bool,
    expires_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
) -> Result<Result<(api_tokens::Model, String), Response>, sea_orm::DbErr> {
    let kind = if set.is_some() { "set" } else { "team" };
    let prefix = format!("sr_{kind}_live_");
    let secret = format!("{prefix}{}", &token::new()[..SECRET_CHARS]);
    let txn = db.begin().await?;
    // The team row lock keeps concurrent creates under the cap.
    teams::Entity::find_by_id(team_id)
        .lock_exclusive()
        .one(&txn)
        .await?;
    // Read again under the lock: a demotion or removal that committed while this waited
    // revoked the member's tokens, and must not be followed by a new one.
    let member = super::teams::membership(&txn, team_id, user_id).await?;
    if !member.is_some_and(|m| Role::parse(&m.role).is_some_and(|r| r.manages())) {
        return Ok(Err(forbidden()));
    }
    if let Some(set) = set {
        // Shared lock: a concurrent set delete waits, then revokes this token too.
        let found = social_sets::Entity::find_by_id(set)
            .filter(social_sets::Column::TeamId.eq(team_id))
            .filter(social_sets::Column::DeletedAt.is_null())
            .lock_shared()
            .one(&txn)
            .await?;
        if found.is_none() {
            return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_set")));
        }
    }
    let count = api_tokens::Entity::find()
        .filter(api_tokens::Column::TeamId.eq(team_id))
        .filter(live())
        .count(&txn)
        .await?;
    if count >= MAX_LIVE_TOKENS {
        return Ok(Err(reply(StatusCode::CONFLICT, "too_many_tokens")));
    }
    let row = api_tokens::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(team_id),
        social_set_id: Set(set),
        name: Set(name),
        token_hash: Set(token::hash(&secret)),
        prefix_hint: Set(secret[..prefix.len() + HINT_CHARS].to_owned()),
        created_by: Set(Some(user_id)),
        expires_at: Set(expires_at),
        read_only: Set(read_only),
        ..Default::default()
    };
    let row = api_tokens::Entity::insert(row)
        .exec_with_returning(&txn)
        .await?;
    txn.commit().await?;
    Ok(Ok((row, secret)))
}

/// Creates a token and answers its secret, once. Owners and admins, with a sign-in from the
/// last 10 minutes (else `403 reauth_required`). At most 20 live tokens per team.
#[utoipa::path(post, path = "/api-tokens", tag = "api-tokens", request_body = NewToken,
    responses((status = 201, body = NewTokenReply), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error)))]
async fn create(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<NewToken>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if crate::http::handlers::review_login::is_demo_email(&t.current.0.email) {
        return reply(StatusCode::FORBIDDEN, "review_account");
    }
    if !t.current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let Some(name) = team::name(&body.name) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name");
    };
    let expires_at = match body.expires_in_days {
        None => None,
        Some(d) if (1..=MAX_EXPIRY_DAYS).contains(&d) => {
            Some((Utc::now() + Duration::days(d)).fixed_offset())
        }
        Some(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_expiry"),
    };
    let made = mint(
        &app.db,
        t.team.id,
        t.current.0.id,
        name,
        body.social_set_id,
        body.read_only,
        expires_at,
    );
    match made.await {
        Ok(Ok((row, secret))) => {
            let body = NewTokenReply {
                token: token_json(row),
                secret,
            };
            (StatusCode::CREATED, Json(body)).into_response()
        }
        Ok(Err(res)) => res,
        Err(e) => internal(e, "api token insert"),
    }
}

/// Revokes a token at once. Owners and admins.
#[utoipa::path(delete, path = "/api-tokens/{id}", tag = "api-tokens",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn revoke(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let done = api_tokens::Entity::update_many()
        .col_expr(
            api_tokens::Column::RevokedAt,
            Utc::now().fixed_offset().into(),
        )
        .filter(api_tokens::Column::Id.eq(id))
        .filter(api_tokens::Column::TeamId.eq(t.team.id))
        .filter(api_tokens::Column::RevokedAt.is_null())
        .exec(&app.db)
        .await;
    match done {
        Ok(r) if r.rows_affected == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "api token revoke"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(me))
        .routes(routes!(list, create))
        .routes(routes!(revoke))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::post("/v1/api-tokens", V1, create),
        Route::delete("/v1/api-tokens/{id}", V1, revoke),
    ]
}
