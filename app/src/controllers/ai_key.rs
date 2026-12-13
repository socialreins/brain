//! A team's own AI provider key (BYOK): Anthropic or OpenAI, or any Anthropic- or
//! OpenAI-compatible endpoint (`base_url` and `model`). AI calls use it when the team's AI
//! source is `own` (`controllers::ai_settings`); saving one makes it so. Owners and admins set,
//! test, read and delete it; it is sealed with the app cipher and never answered again, only
//! its last 4 characters.
use axum::{extract::State, http::StatusCode, response::IntoResponse, response::Response, Json};
use chrono::{DateTime, FixedOffset};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    auth::{internal, Body, FromWeb},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::state::AppState;

#[derive(Serialize, ToSchema)]
pub struct AiKey {
    /// `anthropic` or `openai`: the API the endpoint speaks.
    pub provider: String,
    /// A compatible endpoint's base URL; null for the provider's own.
    pub base_url: Option<String>,
    /// The model; null for ours (`ai::ANTHROPIC_MODEL`, `ai::OPENAI_MODEL`).
    pub model: Option<String>,
    /// The last 4 characters of the key.
    pub last4: String,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiKeyInput {
    /// `anthropic` or `openai`: the API the endpoint speaks. Without a `base_url` the key must
    /// look like that provider's (`sk-ant-`, `sk-`).
    pub provider: String,
    /// The API key, 20 to 300 visible ASCII characters (8 or more with a `base_url`).
    pub key: String,
    /// A compatible endpoint (`https://`, public host, no query), the way its SDK takes it:
    /// an Anthropic one gets `/v1/messages` added, an OpenAI one `/chat/completions`.
    pub base_url: Option<String>,
    /// The model to ask, 1 to 100 visible ASCII characters; needed with a `base_url`.
    pub model: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct AiKeyTest {
    /// The endpoint answered with text.
    pub ok: bool,
    /// The endpoint's HTTP status when it refused (401 is a wrong key, 404 often a wrong model
    /// or base URL); null when it never answered.
    pub status: Option<u16>,
    pub model: Option<String>,
}

/// Tests of a team's key a day: each is one call the team pays its provider for.
const TESTS_PER_DAY: i64 = 50;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Whether `key` looks like a `provider` key. Only a shape check: the key is not tried. A
/// compatible endpoint (`custom`) has keys of its own shape, so only its length and characters
/// are checked.
fn plausible(provider: &str, key: &str, custom: bool) -> bool {
    let prefix = match (provider, custom) {
        (_, true) => "",
        ("anthropic", _) => "sk-ant-",
        ("openai", _) => "sk-",
        _ => return false,
    };
    let shortest = if custom { 8 } else { 20 };
    matches!(provider, "anthropic" | "openai")
        && (shortest..=300).contains(&key.len())
        && key.starts_with(prefix)
        && key.bytes().all(|b| b.is_ascii_graphic())
}

/// A model name: 1 to `MAX_MODEL_CHARS` visible ASCII characters.
fn plausible_model(model: &str) -> bool {
    (1..=crate::ai::MAX_MODEL_CHARS).contains(&model.len())
        && model.bytes().all(|b| b.is_ascii_graphic())
}

/// The team's key for AI calls, the key in clear. `None` when the team has none. The caller
/// must never log or answer the key.
pub async fn key_of(app: &AppState, team: Uuid) -> Result<Option<crate::ai::Target>, DbErr> {
    let row = app
        .db
        .query_one_raw(stmt(
            "SELECT provider, key, base_url, model FROM team_ai_keys WHERE team_id = $1",
            vec![team.into()],
        ))
        .await?;
    let Some(row) = row else { return Ok(None) };
    let provider: String = row.try_get("", "provider")?;
    let base_url: Option<String> = row.try_get("", "base_url")?;
    let model: Option<String> = row.try_get("", "model")?;
    let sealed: Vec<u8> = row.try_get("", "key")?;
    let key = app
        .cipher
        .decrypt(&sealed)
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| DbErr::Custom("ai key not readable".into()))?;
    Ok(Some(crate::ai::Target {
        provider,
        key,
        base_url,
        model,
    }))
}

/// The team's key as `GET` answers it, `None` when it has none.
pub async fn shown(db: &impl ConnectionTrait, team: Uuid) -> Result<Option<AiKey>, DbErr> {
    let found = db
        .query_one_raw(stmt(
            "SELECT provider, base_url, model, last4, updated_at FROM team_ai_keys \
             WHERE team_id = $1",
            vec![team.into()],
        ))
        .await?;
    let read = |r: sea_orm::QueryResult| -> Result<AiKey, DbErr> {
        Ok(AiKey {
            provider: r.try_get("", "provider")?,
            base_url: r.try_get("", "base_url")?,
            model: r.try_get("", "model")?,
            last4: r.try_get("", "last4")?,
            updated_at: r.try_get("", "updated_at")?,
        })
    };
    found.map(read).transpose()
}

/// The team's AI key, without the key itself; `null` when it has none, so a page that only asks
/// whether one is set logs no error. Owners and admins.
#[utoipa::path(get, path = "/team/ai-key", tag = "billing",
    responses((status = 200, body = Option<AiKey>), (status = 401, body = Error),
        (status = 403, body = Error)))]
async fn show(State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    match shown(&app.db, t.team.id).await {
        Ok(Some(k)) => Json(k).into_response(),
        Ok(None) => Json(None::<AiKey>).into_response(),
        Err(e) => internal(e, "ai key read"),
    }
}

/// Sets or replaces the team's AI key and makes it the team's AI source (`own`). `422
/// invalid_key` when the provider or the key's shape is wrong, `invalid_base_url` (not https, a
/// private host, a query) and `invalid_model` (missing with a `base_url`, or not a plain name).
/// Owners and admins, with a sign-in from the last 10 minutes (else `403 reauth_required`).
#[utoipa::path(put, path = "/team/ai-key", tag = "billing", request_body = AiKeyInput,
    responses((status = 200, body = AiKey), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
async fn set(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<AiKeyInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    if !t.current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    let (provider, key) = (body.provider.trim(), body.key.trim());
    let blank = |v: Option<String>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let (base_url, model) = (blank(body.base_url), blank(body.model));
    let base_url = match base_url.map(|b| app.ai.base_url(&b)) {
        Some(None) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_base_url"),
        Some(b) => b,
        None => None,
    };
    if !plausible(provider, key, base_url.is_some()) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_key");
    }
    let model_ok = match &model {
        Some(m) => plausible_model(m),
        None => base_url.is_none(),
    };
    if !model_ok {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_model");
    }
    let last4 = &key[key.len() - 4..];
    // The key and the source change together: a saved key is the one in use.
    let saved = app
        .db
        .query_one_raw(stmt(
            "WITH k AS (INSERT INTO team_ai_keys (team_id, provider, key, last4, base_url, model) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (team_id) DO UPDATE SET provider = EXCLUDED.provider, \
             key = EXCLUDED.key, last4 = EXCLUDED.last4, base_url = EXCLUDED.base_url, \
             model = EXCLUDED.model, updated_at = now() RETURNING updated_at), \
             s AS (INSERT INTO team_ai (team_id, source) VALUES ($1, 'own') \
             ON CONFLICT (team_id) DO UPDATE SET source = 'own', updated_at = now()) \
             SELECT updated_at FROM k",
            vec![
                t.team.id.into(),
                provider.into(),
                app.cipher.encrypt(key.as_bytes()).into(),
                last4.into(),
                base_url.clone().into(),
                model.clone().into(),
            ],
        ))
        .await;
    match saved.map(|r| r.map(|r| r.try_get::<DateTime<FixedOffset>>("", "updated_at"))) {
        Ok(Some(Ok(updated_at))) => Json(AiKey {
            provider: provider.into(),
            base_url,
            model,
            last4: last4.into(),
            updated_at,
        })
        .into_response(),
        Ok(_) => internal("no row", "ai key upsert"),
        Err(e) => internal(e, "ai key upsert"),
    }
}

/// Deletes the team's AI key, `204`. A team whose source is `own` then has no key: its AI calls
/// are skipped `no_ai_key` until it saves another or picks another source. Owners and admins.
#[utoipa::path(delete, path = "/team/ai-key", tag = "billing",
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = app
        .db
        .execute_raw(stmt(
            "DELETE FROM team_ai_keys WHERE team_id = $1",
            vec![t.team.id.into()],
        ))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "ai key delete"),
    }
}

/// Tries the team's saved key with one short call: whether the endpoint answers with text, and
/// its status when it refuses. `404` with no key. Owners and admins, 50 a day (`429`); the call
/// is the team's own, so nothing is metered.
#[utoipa::path(post, path = "/team/ai-key/test", tag = "billing",
    responses((status = 200, body = AiKeyTest), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
async fn test(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let target = match key_of(&app, t.team.id).await {
        Ok(Some(k)) => k,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "ai key read"),
    };
    let cap = [(format!("ai-key-test:team:{}", t.team.id), TESTS_PER_DAY)];
    match crate::rate_limit::daily_reserve(&app.db, &cap).await {
        Ok(Some(_)) => {}
        Ok(None) => return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        Err(e) => return internal(e, "ai key test cap"),
    }
    let system = "Answer with the single word OK.";
    let answer = app.ai.write(&target, system, "Say OK.").await;
    let test = match answer {
        Ok((text, model)) => AiKeyTest {
            ok: !text.trim().is_empty(),
            status: None,
            model: Some(model),
        },
        Err(status) => AiKeyTest {
            ok: false,
            status,
            model: target.model.clone(),
        },
    };
    Json(test).into_response()
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(show, set, destroy))
        .routes(routes!(test))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::get("/v1/team/ai-key", V1, show),
        Route::put("/v1/team/ai-key", V1, set),
        Route::delete("/v1/team/ai-key", V1, destroy),
        Route::post("/v1/team/ai-key/test", V1, test),
    ]
}

#[cfg(test)]
mod tests {
    use super::plausible;

    #[test]
    fn key_shapes() {
        let p = |provider: &str, key: &str| plausible(provider, key, false);
        let a = format!("sk-ant-{}", "x".repeat(30));
        assert!(p("anthropic", &a));
        assert!(p("openai", "sk-proj-abcdefghijklmnopqrstuvwxyz"));
        assert!(!p("openai", "abcdefghijklmnopqrstuvwxyz"));
        assert!(!p("anthropic", "sk-abcdefghijklmnopqrstuvwxyz"));
        assert!(!p("gemini", &a));
        assert!(!p("openai", "sk-short"));
        assert!(!p("openai", &format!("sk-{}", "é".repeat(20))));
        assert!(!p("openai", "sk-abcdefghij klmnopqrstuvwxyz"));
        assert!(!p("openai", &format!("sk-{}", "a".repeat(300))));
        // A compatible endpoint's key has its own shape.
        assert!(plausible("openai", "gsk_abcdefgh", true));
        assert!(!plausible("openai", "gsk_abc", true));
        assert!(!plausible("gemini", "gsk_abcdefgh", true));
        assert!(!plausible("openai", "gsk abcdefgh", true));
    }

    #[test]
    fn model_names() {
        use super::plausible_model;
        assert!(plausible_model("llama-3.3-70b-versatile"));
        assert!(plausible_model("anthropic/claude-haiku-5-5"));
        assert!(!plausible_model(""));
        assert!(!plausible_model("a model"));
        assert!(!plausible_model(&"m".repeat(101)));
    }
}
