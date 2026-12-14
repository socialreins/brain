//! Connected social accounts of the current team. Members list them; owners and admins connect,
//! regroup and disconnect them. Tokens never leave brain: they are sealed at rest and absent from
//! every response. Every account stays in the team's default set. OAuth providers connect in
//! their own controllers (`threads.rs`, `meta.rs`, `linkedin.rs`, `youtube.rs`, `x.rs`, `tiktok.rs`, `pinterest.rs`, `mastodon.rs`) and save through `save_account`, and so does `telegram.rs` (a bot token, no OAuth). The list takes an API
//! token too; a set token sees only its set's accounts, each showing that set alone.
use crate::bridge::{Old, OldBody};
use std::collections::{HashMap, HashSet};

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use sea_orm::{
    sea_query::{Alias, Expr, ExprTrait, Query, SelectStatement},
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Statement, TransactionTrait,
};
use uuid::Uuid;

use crate::http::handlers::api_tokens::Actor;
use crate::http::handlers::auth::{internal, Body, CurrentUser, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::connections::{AccountDefault, AccountPlan, AccountSets, BlueskyLogin};
use crate::http::resources::connections::{Connection, Provider};
use crate::http::resources::waitlist::Error;
use crate::jobs::expiry::{self};
use crate::services::connectors::bluesky::{self, Error as BlueskyError};
use crate::services::rate_limit::{daily_refund, daily_reserve, ClientIp};
use crate::{
    models::{
        chrono_of, db_err, social_account_social_set as membership, SocialAccount, SocialSet,
    },
    state::AppState,
};

/// Daily caps on Bluesky connect attempts (`rate_limit::daily_reserve`), failures included.
const BLUESKY_PER_USER: i64 = 30;
const BLUESKY_PER_DID: i64 = 10;
/// Failed passwords on one account (DID) across every team, so many teams cannot brute-force
/// it. Only failures stay counted, so a flood ages out within a day.
const BLUESKY_FAILURES_PER_DID: i64 = 20;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

fn bluesky_error(e: BlueskyError) -> Response {
    let status = match e {
        // Not 401: the web app reads that as a lost session.
        BlueskyError::InvalidHandle
        | BlueskyError::UnsupportedPds
        | BlueskyError::InvalidCredentials => StatusCode::UNPROCESSABLE_ENTITY,
        BlueskyError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        BlueskyError::Unreachable => StatusCode::BAD_GATEWAY,
    };
    reply(status, e.code())
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

/// Ids of every live (not deleted) set; links to deleted sets are kept for a restore but hidden.
pub(crate) fn live_sets() -> SelectStatement {
    Query::select()
        .column(Alias::new("id"))
        .from(Alias::new("social_sets"))
        .and_where(Expr::col(Alias::new("deleted_at")).is_null())
        .to_owned()
}

/// Live set ids per account, for `accounts`.
async fn set_ids(
    db: &impl ConnectionTrait,
    accounts: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Uuid>>, DbErr> {
    let rows = membership::Entity::find()
        .filter(membership::Column::SocialAccountId.is_in(accounts.iter().copied()))
        .filter(membership::Column::SocialSetId.in_subquery(live_sets()))
        .order_by_asc(membership::Column::SocialSetId)
        .all(db)
        .await?;
    let mut map: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for r in rows {
        map.entry(r.social_account_id)
            .or_default()
            .push(r.social_set_id);
    }
    Ok(map)
}

fn connection_json(a: SocialAccount, set_ids: Vec<Uuid>) -> Connection {
    let status = expiry::status(&a, Utc::now());
    let mastodon_limits = (a.provider == "mastodon")
        .then(|| crate::services::connectors::mastodon::Limits::from_meta(&a.meta));
    let telegram_inbox =
        (a.provider == "telegram").then(|| a.meta["inbox"]["enabled"].as_bool() == Some(true));
    Connection {
        status,
        id: a.id,
        provider: a.provider,
        external_id: a.external_id,
        handle: a.handle,
        display_name: a.display_name,
        avatar_url: a.avatar_url,
        token_expires_at: a.token_expires_at.map(chrono_of),
        dm_access: a.dm_access,
        webhook_error: a.meta["webhook_error"].as_str().map(str::to_owned),
        reconnect: a.meta["reconnect"].as_bool() == Some(true),
        replies_denied: a.meta["replies_denied"].as_bool() == Some(true),
        long_posts: crate::http::handlers::x::x_long_posts(&a.meta),
        detected_long_posts: a.meta["long_posts"].as_bool(),
        plan: a.meta["plan"].as_str().map(str::to_owned),
        default_board_id: a.meta["default_board_id"].as_str().map(str::to_owned),
        default_board_name: a.meta["default_board_name"].as_str().map(str::to_owned),
        mastodon_limits,
        telegram_inbox,
        post_by_default: a.post_by_default,
        set_ids,
        created_at: chrono_of(a.created_at),
    }
}

async fn one_json(db: &impl ConnectionTrait, a: SocialAccount) -> Result<Connection, DbErr> {
    let mut sets = set_ids(db, &[a.id]).await?;
    let ids = sets.remove(&a.id).unwrap_or_default();
    Ok(connection_json(a, ids))
}

async fn default_set(team_id: Uuid) -> Result<Uuid, DbErr> {
    SocialSet::query()
        .filter(SocialSet::team_id.eq(team_id))
        .filter(SocialSet::is_default.eq(true))
        .first()
        .await
        .map_err(db_err)?
        .map(|s| s.id)
        .ok_or_else(|| DbErr::RecordNotFound("team has no default set".into()))
}

/// The current team's connected accounts, oldest first. Never includes tokens.
#[utoipa::path(get, path = "/connections", tag = "connections",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = [Connection]), (status = 401, body = Error)))]
pub async fn list(Old(State(app)): Old<State<AppState>>, Old(a): Old<Actor>) -> Response {
    list_connections(&app, &a).await
}

/// The body of `GET /connections`, shared with the MCP `list-social-accounts` tool.
pub async fn list_connections(app: &AppState, a: &Actor) -> Response {
    let found = async {
        let mut sel = SocialAccount::query().filter(SocialAccount::team_id.eq(a.team.id));
        if let Some(own) = a.set_id() {
            sel = sel.filter(SocialAccount::in_set(own));
        }
        let rows = sel
            .order_by(SocialAccount::created_at.asc())
            .order_by(SocialAccount::id.asc())
            .get()
            .await
            .map_err(db_err)?;
        let ids: Vec<Uuid> = rows.iter().map(|a| a.id).collect();
        let mut sets = set_ids(&app.db, &ids).await?;
        Ok::<_, DbErr>(
            rows.into_iter()
                .map(|acc| {
                    let mut ids = sets.remove(&acc.id).unwrap_or_default();
                    // A set token learns of no other set.
                    if let Some(own) = a.set_id() {
                        ids.retain(|&id| id == own);
                    }
                    connection_json(acc, ids)
                })
                .collect::<Vec<_>>(),
        )
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "connection list"),
    }
}

/// Every provider and whether this install can connect it.
#[utoipa::path(get, path = "/connections/providers", tag = "connections",
    responses((status = 200, body = [Provider]), (status = 401, body = Error)))]
pub async fn providers(
    Old(State(app)): Old<State<AppState>>,
    Old(_): Old<CurrentUser>,
) -> Json<Vec<Provider>> {
    Json(
        app.providers()
            .into_iter()
            .map(|(p, configured)| Provider {
                provider: p.into(),
                configured,
            })
            .collect(),
    )
}

/// Connects a Bluesky account with an app password, or replaces the stored app password when
/// the team already has it (`200` instead of `201`). Owners and admins. Throttled like sign-in:
/// per IP and 5 a minute per user, 30 a day per user, 10 a day per account in one team, and 20
/// refused passwords a day per account across all teams (not counted against a team that
/// already holds the account). A wrong password and an account password
/// both answer `invalid_credentials`, so web should say "use an app password" there.
#[utoipa::path(post, path = "/connections/bluesky", tag = "connections", request_body = BlueskyLogin,
    responses((status = 201, body = Connection), (status = 200, body = Connection),
        (status = 401, body = Error), (status = 403, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 502, body = Error)))]
pub async fn connect_bluesky(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(ClientIp(ip)): Old<ClientIp>,
    Old(t): Old<InTeam>,
    OldBody(Body(body)): OldBody<Body<BlueskyLogin>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let user_id = t.current.0.id;
    if !app.login_limiter.allow(&app.db, ip).await
        || !app.connect_limiter.hit(&app.db, user_id).await
    {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(handle) = bluesky::handle(&body.handle) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_handle");
    };
    if body.app_password.is_empty() || body.app_password.len() > 256 {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_credentials");
    }
    // Counted before resolving, so lookups of handles that do not resolve use it up too.
    let user_cap = [(format!("bluesky:user:{user_id}"), BLUESKY_PER_USER)];
    let mut reserved = match daily_reserve(&app.db, &user_cap).await {
        Ok(Some(ids)) => ids,
        Ok(None) => return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        Err(e) => return internal(e, "bluesky cap"),
    };
    // No credentials leave brain until the handle and its DID point at each other.
    let id = match app.bluesky.resolve(&handle).await {
        Ok(id) => id,
        Err(e) => {
            // An outage is not the caller's attempt.
            if e == BlueskyError::Unreachable {
                daily_refund(&app.db, &reserved).await;
            }
            return bluesky_error(e);
        }
    };
    // Caps key on the DID: one account can have many handles, and a handle can move.
    let did = id.did.clone();
    // Per team, so strangers failing on an account cannot lock its owner's team out.
    let did_cap = [(format!("bluesky:did:{}:{did}", t.team.id), BLUESKY_PER_DID)];
    match daily_reserve(&app.db, &did_cap).await {
        Ok(Some(ids)) => reserved.extend(ids),
        Ok(None) => {
            daily_refund(&app.db, &reserved).await;
            return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        }
        Err(e) => {
            daily_refund(&app.db, &reserved).await;
            return internal(e, "bluesky cap");
        }
    }
    let held = SocialAccount::query()
        .filter(SocialAccount::team_id.eq(t.team.id))
        .filter(SocialAccount::provider.eq("bluesky"))
        .filter(SocialAccount::external_id.eq(did.as_str()))
        .exists()
        .await;
    let held = match held {
        Ok(found) => found,
        Err(e) => {
            daily_refund(&app.db, &reserved).await;
            return internal(e, "bluesky account lookup");
        }
    };
    // Reserved up front so parallel guesses cannot pass it, and given back unless the password
    // was refused. A team reconnecting an account it holds is exempt, so a failure flood from
    // elsewhere cannot keep it from replacing its own app password.
    let failure = if held {
        Vec::new()
    } else {
        let failure_cap = [(format!("bluesky:failed:{did}"), BLUESKY_FAILURES_PER_DID)];
        match daily_reserve(&app.db, &failure_cap).await {
            Ok(Some(ids)) => ids,
            Ok(None) => {
                daily_refund(&app.db, &reserved).await;
                return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
            }
            Err(e) => {
                daily_refund(&app.db, &reserved).await;
                return internal(e, "bluesky cap");
            }
        }
    };
    let verified = app.bluesky.connect(id, &handle, &body.app_password).await;
    if !matches!(verified, Err(BlueskyError::InvalidCredentials)) {
        daily_refund(&app.db, &failure).await;
    }
    let verified = match verified {
        Ok(a) => a,
        Err(e) => {
            // A refused password counts; an outage is not the caller's attempt.
            if e == BlueskyError::Unreachable {
                daily_refund(&app.db, &reserved).await;
            }
            return bluesky_error(e);
        }
    };
    let new_id = Uuid::now_v7();
    let row = NewAccount {
        id: new_id,
        team_id: t.team.id,
        provider: "bluesky".into(),
        external_id: verified.did,
        handle: Some(verified.handle),
        display_name: verified.display_name,
        avatar_url: verified.avatar,
        access_token: app.cipher.encrypt(body.app_password.as_bytes()),
        token_expires_at: None,
        meta: serde_json::json!({ "pds": verified.pds }),
        dm_access: verified.dm_access,
        created_by: Some(user_id),
    };
    // A reconnect takes the new password and profile.
    let refresh = [
        AccountColumn::Handle,
        AccountColumn::DisplayName,
        AccountColumn::AvatarUrl,
        AccountColumn::AccessToken,
        AccountColumn::Meta,
        AccountColumn::DmAccess,
        AccountColumn::InboxErrorAt,
        AccountColumn::UpdatedAt,
    ];
    match save_account(&app, (t.team.id, new_id), row, refresh).await {
        Err(e) if crate::services::billing::is_account_limit(&e) => {
            crate::http::handlers::billing::plan_limit(crate::services::billing::Limit::Accounts)
        }
        Ok((true, json)) => (StatusCode::CREATED, Json(json)).into_response(),
        Ok((false, json)) => Json(json).into_response(),
        Err(e) => internal(e, "bluesky account save"),
    }
}

/// A connected account as the connect flows build it: what an account is made of when a team
/// connects it. The ingest cursors and flags start at the table's defaults.
pub(crate) struct NewAccount {
    pub id: Uuid,
    pub team_id: Uuid,
    pub provider: String,
    pub external_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// Sealed by the cipher.
    pub access_token: Vec<u8>,
    pub token_expires_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    pub meta: serde_json::Value,
    pub dm_access: bool,
    pub created_by: Option<Uuid>,
}

/// The columns a reconnect takes from the new connect: the rest of the stored row stays.
#[derive(Clone, Copy)]
pub(crate) enum AccountColumn {
    Handle,
    DisplayName,
    AvatarUrl,
    AccessToken,
    TokenExpiresAt,
    Meta,
    DmAccess,
    InboxErrorAt,
    UpdatedAt,
}

impl AccountColumn {
    fn name(self) -> &'static str {
        match self {
            Self::Handle => "handle",
            Self::DisplayName => "display_name",
            Self::AvatarUrl => "avatar_url",
            Self::AccessToken => "access_token",
            Self::TokenExpiresAt => "token_expires_at",
            Self::Meta => "meta",
            Self::DmAccess => "dm_access",
            Self::InboxErrorAt => "inbox_error_at",
            Self::UpdatedAt => "updated_at",
        }
    }
}

/// Saves a newly connected account (`row`, with id `new_id`), or, when the team already holds it,
/// updates that row's `refresh` columns and keeps its id, sets and creator. Either way the
/// account is in the team's default set. Returns whether it is new, and its JSON.
pub(crate) async fn save_account(
    app: &AppState,
    (team_id, new_id): (Uuid, Uuid),
    row: NewAccount,
    refresh: impl IntoIterator<Item = AccountColumn>,
) -> Result<(bool, Connection), DbErr> {
    let txn = app.db.begin().await?;
    if app.billing_enabled {
        // One connect at a time per team, so two cannot both take the last place.
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT 1 FROM teams WHERE id = $1 FOR NO KEY UPDATE",
            [team_id.into()],
        ))
        .await?;
    }
    let set = default_set(team_id).await?;
    let refresh = refresh
        .into_iter()
        .map(|c| format!("{0} = EXCLUDED.{0}", c.name()))
        .collect::<Vec<_>>()
        .join(", ");
    let upsert = format!(
        "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, display_name, \
         avatar_url, access_token, token_expires_at, meta, dm_access, created_by, created_at, \
         updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, now(), now()) \
         ON CONFLICT (team_id, provider, external_id) DO UPDATE SET {refresh} RETURNING *"
    );
    let saved = txn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            upsert,
            [
                row.id.into(),
                row.team_id.into(),
                row.provider.into(),
                row.external_id.into(),
                row.handle.into(),
                row.display_name.into(),
                row.avatar_url.into(),
                row.access_token.into(),
                row.token_expires_at.into(),
                row.meta.into(),
                row.dm_access.into(),
                row.created_by.into(),
            ],
        ))
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the saved account".into()))?;
    let account = SocialAccount::from_result(&saved)?;
    let link = membership::ActiveModel {
        social_account_id: Set(account.id),
        social_set_id: Set(set),
    };
    membership::Entity::insert(link)
        .on_conflict_do_nothing()
        .exec_without_returning(&txn)
        .await?;
    let created = account.id == new_id;
    if created {
        // The same account disconnected within 30 days gets its history back (decision 0041).
        crate::services::account_archive::restore(&txn, &account).await;
    }
    if created && app.billing_enabled {
        let max = crate::services::billing::limits_of(true, &txn, team_id)
            .await?
            .accounts;
        let have: i64 = txn
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM social_accounts WHERE team_id = $1",
                [team_id.into()],
            ))
            .await?
            .map_or(Ok(0), |r| r.try_get("", "n"))?;
        if max.is_some_and(|m| have > m) {
            // Dropping the transaction takes the new account back.
            return Err(DbErr::Custom(
                crate::services::billing::ACCOUNT_LIMIT.into(),
            ));
        }
    }
    if !created {
        // A reconnect mends what made a read fail, a lost permission above all.
        crate::services::metrics::reset(&txn, account.id).await?;
    }
    let json = one_json(&txn, account).await?;
    txn.commit().await.map(|_| (created, json))
}

/// The team's account `id` (of `provider`, when given), locked for update in `db`'s transaction.
async fn locked(
    db: &impl ConnectionTrait,
    team: Uuid,
    id: Uuid,
    provider: Option<&str>,
) -> Result<Option<SocialAccount>, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT * FROM social_accounts WHERE id = $1 AND team_id = $2 \
             AND ($3::text IS NULL OR provider = $3) FOR UPDATE",
            [id.into(), team.into(), provider.map(str::to_owned).into()],
        ))
        .await?;
    row.map(|r| SocialAccount::from_result(&r)).transpose()
}

/// Replaces the sets an account belongs to. Owners and admins. Every id must be a live set of
/// the current team, and the default set must stay.
#[utoipa::path(put, path = "/connections/{id}/sets", tag = "connections", request_body = AccountSets,
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Connection), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn update_sets(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Path(id): Path<Uuid>,
    OldBody(Body(body)): OldBody<Body<AccountSets>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let wanted: HashSet<Uuid> = body.set_ids.into_iter().collect();
    let done = async {
        let txn = app.db.begin().await?;
        // The row lock serializes concurrent updates of one account.
        let acct = locked(&txn, t.team.id, id, None).await?;
        let Some(acct) = acct else {
            return Ok(Err(not_found()));
        };
        let sets = SocialSet::query()
            .filter(SocialSet::team_id.eq(t.team.id))
            .filter(SocialSet::deleted_at.is_null())
            .filter(SocialSet::id.is_in(wanted.iter().copied().collect::<Vec<_>>()))
            .get()
            .await
            .map_err(db_err)?;
        if sets.len() != wanted.len() {
            return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_sets")));
        }
        if !sets.iter().any(|s| s.is_default) {
            let code = "default_set_required";
            return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
        }
        // Links to deleted sets stay, so restoring a set brings its accounts back.
        membership::Entity::delete_many()
            .filter(membership::Column::SocialAccountId.eq(id))
            .filter(membership::Column::SocialSetId.in_subquery(live_sets()))
            .exec(&txn)
            .await?;
        let links = sets.iter().map(|s| membership::ActiveModel {
            social_account_id: Set(id),
            social_set_id: Set(s.id),
        });
        membership::Entity::insert_many(links)
            .exec_without_returning(&txn)
            .await?;
        let json = one_json(&txn, acct).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(json))
    };
    match done.await {
        Ok(Ok(json)) => Json(json).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "connection sets"),
    }
}

/// Sets whether the composer ticks an account for a new post. Owners and admins; `404` for an
/// account of another team.
#[utoipa::path(put, path = "/connections/{id}/default", tag = "connections", request_body = AccountDefault,
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Connection), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
pub async fn update_default(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Path(id): Path<Uuid>,
    OldBody(Body(body)): OldBody<Body<AccountDefault>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let done = async {
        let txn = app.db.begin().await?;
        let acct = locked(&txn, t.team.id, id, None).await?;
        let Some(mut acct) = acct else {
            return Ok(Err(not_found()));
        };
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE social_accounts SET post_by_default = $2 WHERE id = $1",
            [id.into(), body.post_by_default.into()],
        ))
        .await?;
        acct.post_by_default = body.post_by_default;
        let json = one_json(&txn, acct).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(json))
    };
    match done.await {
        Ok(Ok(json)) => Json(json).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "connection default"),
    }
}

/// Sets which X plan an X account is on, which decides how long its posts may be and beats what
/// X reported (`null` removes the setting). Owners and admins; `404` for an account of another
/// team or a network other than X.
#[utoipa::path(put, path = "/connections/{id}/plan", tag = "connections", request_body = AccountPlan,
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Connection), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn update_plan(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Path(id): Path<Uuid>,
    OldBody(Body(body)): OldBody<Body<AccountPlan>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if !matches!(body.plan.as_deref(), None | Some("free" | "paid")) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_plan");
    }
    let done = async {
        let txn = app.db.begin().await?;
        let acct = locked(&txn, t.team.id, id, Some("x")).await?;
        let Some(mut acct) = acct else {
            return Ok(Err(not_found()));
        };
        match &body.plan {
            Some(plan) => acct.meta["plan"] = plan.clone().into(),
            None => {
                acct.meta.as_object_mut().map(|m| m.remove("plan"));
            }
        }
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE social_accounts SET meta = $2 WHERE id = $1",
            [id.into(), acct.meta.clone().into()],
        ))
        .await?;
        let json = one_json(&txn, acct).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(json))
    };
    match done.await {
        Ok(Ok(json)) => Json(json).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "connection plan"),
    }
}

/// Disconnects an account and deletes its stored token, its inbox items and the contacts left
/// with no inbox items. Owners and admins, with a sign-in from
/// the last 10 minutes (else `403 reauth_required`).
#[utoipa::path(delete, path = "/connections/{id}", tag = "connections",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn disconnect(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if !t.current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let gone = SocialAccount::query()
        .filter(SocialAccount::id.eq(id))
        .filter(SocialAccount::team_id.eq(t.team.id))
        .first()
        .await
        .map_err(db_err);
    let gone = match gone {
        Ok(found) => found,
        Err(e) => return internal(e, "connection read"),
    };
    // Telegram keeps calling the webhook of a bot until told not to.
    if let Some(account) = gone.as_ref().filter(|a| a.provider == "telegram") {
        if let Err(e) = crate::services::telegram_inbox::switch_off(&app, account).await {
            tracing::warn!(error = %e.code(), "telegram webhook not removed on disconnect");
        }
    }
    // Its inbox items go with it, and so do the contacts that then have none left.
    let deleted = async {
        let txn = app.db.begin().await?;
        // Its history is kept for 30 days, for the same account connected again (decision 0041).
        if let Some(account) = &gone {
            crate::services::account_archive::archive(&txn, account).await;
        }
        let done = txn
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM social_accounts WHERE id = $1 AND team_id = $2",
                [id.into(), t.team.id.into()],
            ))
            .await?;
        if done.rows_affected() == 1 {
            // Imported contacts have no items and are the team's own; only the ones the inbox
            // made, with nothing left, go.
            let orphans = "DELETE FROM contacts c WHERE c.team_id = $1 AND c.platform <> 'import' \
                           AND NOT EXISTS (SELECT 1 FROM inbox_items i WHERE i.contact_id = c.id)";
            txn.execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DbBackend::Postgres,
                orphans,
                [t.team.id.into()],
            ))
            .await?;
        }
        txn.commit().await?;
        Ok::<_, DbErr>(done)
    };
    match deleted.await {
        Ok(r) if r.rows_affected() == 1 => {
            if let Some(gone) = gone {
                crate::http::handlers::meta::unsubscribe(&app, &gone).await;
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => not_found(),
        Err(e) => internal(e, "connection delete"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list,
    providers,
    connect_bluesky,
    update_sets,
    update_default,
    update_plan,
    disconnect
))]
pub struct Doc;
