//! Routes: `/health`, `/version`, `/auth/*`, `/openapi.json`, the documented `/v1` API
//! (waitlist, the admin console, contact, teams, API tokens, webhooks, connections, social sets, posting queues, posts, lists,
//! the media library and snippets, inboxes, contacts, broadcasts, newsletters, testimonials,
//! automations, public post pages), `/webhooks/meta` (Facebook and Instagram deliveries), `/mcp` (see `crate::mcp`), the Threads and Meta connect pages and
//! `/media/{name}` (stored post files for platforms that download them).
pub mod health;
pub mod numbered;
pub mod oauth;
pub mod table;

use axum::{
    http::{header, HeaderValue, Method},
    response::IntoResponse,
    Json, Router,
};
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::{
        predicate::{Predicate as _, SizeAbove},
        CompressionLayer,
    },
    cors::{AllowOrigin, CorsLayer},
    set_header::SetResponseHeaderLayer,
    trace::TraceLayer,
};
use utoipa::{
    openapi::{
        security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme},
        Server,
    },
    OpenApi,
};
use utoipa_axum::router::OpenApiRouter;

use crate::{config::Config, state::AppState};

/// Largest `/v1` and `/auth` request body; a waitlist signup is well under 1 KB.
pub(crate) const MAX_BODY_BYTES: usize = 4096;
/// Passkey bodies carry an attestation or assertion, which can run past 4 KiB.
pub(crate) const MAX_PASSKEY_BODY_BYTES: usize = 16 * 1024;
/// 50 sign-up domains can pass 4 KiB.
pub(crate) const MAX_ADMIN_BODY_BYTES: usize = 16 * 1024;
pub(crate) const MAX_AUTOMATION_BODY_BYTES: usize = 32 * 1024;
/// A contact message, or a draft for AI writing help, of 5000 characters can pass 4 KiB.
pub(crate) const MAX_CONTACT_BODY_BYTES: usize = 32 * 1024;
/// A post group carries a body and media per platform, a post a thread of up to 26 posts;
/// `/mcp` takes the same.
pub(crate) const MAX_GROUP_BODY_BYTES: usize = 64 * 1024;
/// A newsletter body of 20000 characters, each up to 4 bytes and some escaped.
pub(crate) const MAX_NEWSLETTER_BODY_BYTES: usize = 128 * 1024;
/// A bulk inbox change names up to 200 items, each a UUID: about 8 KB.
pub(crate) const MAX_BULK_BODY_BYTES: usize = 16 * 1024;
/// 2000 contacts with a handle, a name, an email and 20 tags each; the web app caps its CSV at
/// 1 MB, which a JSON array can grow past.
pub(crate) const MAX_CONTACTS_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(OpenApi)]
#[openapi(
    info(title = "SocialReins brain", version = "0.2.0"),
    servers((url = "/v1"))
)]
struct ApiDoc;

/// Every `/v1` route, with paths relative to the `/v1` server URL.
fn api() -> OpenApiRouter<AppState> {
    let mut doc = ApiDoc::openapi();
    // utoipa fills these from Cargo metadata, which has none to give.
    doc.info.description = None;
    doc.info.license = None;
    OpenApiRouter::with_openapi(doc)
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::Documented::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::waitlist::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::admin::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::account::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::teams::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::team_slugs::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::api_tokens::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::billing::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::ai_key::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::reply_setup::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::reply_learning::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::ai_settings::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::ai_compose::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::stripe::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::webhooks::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::chat_channels::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::connections::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::meta::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::pinterest::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::tiktok::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::telegram::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::social_sets::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::queue::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::posts::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            <crate::http::handlers::posts::GroupsDoc as utoipa::OpenApi>::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::subscribers::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::idempotency::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::lists::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::labels::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            <crate::http::handlers::library::MediaDoc as utoipa::OpenApi>::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::uploads::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            <crate::http::handlers::library::SnippetsDoc as utoipa::OpenApi>::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::feeds::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::inbox::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::inbox_actions::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::x_inbox::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::youtube_inbox::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::contacts::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::broadcasts::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::newsletters::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::analytics::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::views::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::tasks::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::automations::Doc::openapi(),
        ))
}

/// The request span. Logs the path only (no query), with the token in `/auth/magic/{token}`,
/// `/v1/invitations/{token}`, `/v1/public/review/{token}`, `/review-login/{token}`, `/mcp/{token}` and `/media/{name}` replaced, so a
/// sign-in, invitation, review login or media link never reaches the log.
/// Headers are not logged, so neither is an API token's `Authorization` header.
fn span(req: &axum::http::Request<axum::body::Body>) -> tracing::Span {
    let path = logged_path(req.uri().path());
    tracing::debug_span!("request", method = %req.method(), path)
}

/// `path` with the secret segment of token-bearing routes replaced.
fn logged_path(path: &str) -> &str {
    if path.starts_with("/auth/magic/") {
        "/auth/magic/{token}"
    } else if path.starts_with("/v1/invitations/") {
        "/v1/invitations/{token}"
    } else if path.starts_with("/review-login/") {
        "/review-login/{token}"
    } else if path.starts_with("/v1/public/review/") {
        "/v1/public/review/{token}"
    } else if path.starts_with("/mcp/") {
        "/mcp/{token}"
    } else if path.starts_with("/media/") {
        "/media/{name}"
    } else {
        path
    }
}

/// A handler that panicked: logged as an error and answered with a 500 (without this the
/// connection just drops and the edge shows its own 502 page).
pub(crate) fn panic_response(
    panic: Box<dyn std::any::Any + Send + 'static>,
) -> axum::response::Response {
    let what = panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    tracing::error!(panic = %what, "request handler panicked");
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": "internal_error"})),
    )
        .into_response()
}

/// The `/v1` routes, the `/auth` ones, and the OpenAPI document of both.
fn documented() -> (Router<AppState>, Router<AppState>, utoipa::openapi::OpenApi) {
    let (v1, mut doc) = api().split_for_parts();
    let (auth_api, mut auth_doc) = OpenApiRouter::<AppState>::with_openapi(
        <crate::http::handlers::auth::Doc as utoipa::OpenApi>::openapi(),
    )
    .split_for_parts();
    for item in auth_doc.paths.paths.values_mut() {
        item.servers = Some(vec![Server::new("/")]);
    }
    doc.merge(auth_doc);
    let components = doc.components.get_or_insert_default();
    components.add_security_scheme(
        "session",
        SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(
            crate::http::handlers::auth::SESSION_COOKIE,
        ))),
    );
    components.add_security_scheme(
        "api_token",
        SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
    );
    (v1, auth_api, doc)
}

/// The OpenAPI document `GET /openapi.json` serves.
pub fn openapi() -> utoipa::openapi::OpenApi {
    documented().2
}

/// The layers every answer passes through: panics become a 500, CORS, the request span, HSTS,
/// noindex and JSON compression. Outermost: the Laravel crate (`socialreins-brain-laravel`) puts
/// them around its router.
pub fn wrap<S: Clone + Send + Sync + 'static>(router: Router<S>, config: &Config) -> Router<S> {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(config.cors_origins.clone()))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        // `X-Team`: the web app names the team of each call (`teams::InTeam`).
        .allow_headers([
            header::CONTENT_TYPE,
            header::HeaderName::from_static(crate::http::handlers::teams::TEAM_HEADER),
        ])
        // `x-total-count`: the capped lists (broadcasts, newsletters) say in it how many rows
        // there are in all. Browsers hide response headers from cross-origin scripts unless
        // they are named here.
        .expose_headers([header::HeaderName::from_static("x-total-count")])
        // The header makes every call preflighted; browsers may reuse the answer for an hour.
        .max_age(std::time::Duration::from_secs(3600))
        // The web app sends the session cookie on cross-origin calls to `/auth/*`.
        .allow_credentials(true);
    router
        // Innermost, so the 500 still gets the CORS headers and the request span.
        .layer(CatchPanicLayer::custom(panic_response))
        .layer(cors)
        .layer(TraceLayer::new_for_http().make_span_with(span))
        // Browsers ignore this over plain http, so local dev is unaffected; it matches the web app's.
        .layer(SetResponseHeaderLayer::overriding(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        ))
        // No page here is for people, so no search engine should index one.
        .layer(SetResponseHeaderLayer::overriding(
            header::HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex, nofollow"),
        ))
        // JSON only: a post list is several MB and compresses 5 to 8 times, while media streams
        // (`/media`) are already compressed and are sent with a length and ranges.
        .layer(CompressionLayer::new().compress_when(SizeAbove::new(1024).and(JsonOnly)))
}

/// Compresses responses whose type is JSON (`application/json`, `application/problem+json`).
#[derive(Clone, Copy)]
struct JsonOnly;

impl tower_http::compression::predicate::Predicate for JsonOnly {
    fn should_compress<B>(&self, response: &axum::http::Response<B>) -> bool
    where
        B: axum::body::HttpBody,
    {
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("application/") && t.contains("json"))
    }
}

#[cfg(test)]
mod tests {
    use super::{logged_path, panic_response};
    use axum::{routing::get, Router};
    use tower_http::catch_panic::CatchPanicLayer;

    fn boom() -> &'static str {
        panic!("boom")
    }

    #[tokio::test]
    async fn a_panicking_handler_answers_500_and_the_server_goes_on() {
        let app = Router::new()
            .route("/boom", get(|| async { boom() }))
            .route("/ok", get(|| async { "fine" }))
            .layer(CatchPanicLayer::custom(panic_response));
        let s = axum_test::TestServer::new(app);
        let res = s.get("/boom").await;
        res.assert_status(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        res.assert_json(&serde_json::json!({"error": "internal_error"}));
        s.get("/ok").await.assert_text("fine");
    }

    #[test]
    fn secret_path_segments_never_reach_the_log() {
        for (path, logged) in [
            ("/auth/magic/abc123", "/auth/magic/{token}"),
            ("/v1/invitations/abc123", "/v1/invitations/{token}"),
            ("/review-login/abc123", "/review-login/{token}"),
            ("/media/abc123.png", "/media/{name}"),
            ("/mcp/sr_team_live_abc", "/mcp/{token}"),
            ("/auth/me", "/auth/me"),
        ] {
            assert_eq!(logged_path(path), logged);
        }
    }
}
