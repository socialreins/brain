//! Routes: `/health`, `/version`, `/auth/*`, `/openapi.json`, the documented `/v1` API
//! (waitlist, the admin console, contact, teams, API tokens, webhooks, connections, social sets, posting queues, posts, lists,
//! the media library and snippets, inboxes, contacts, broadcasts, newsletters, testimonials,
//! automations, public post pages), `/webhooks/meta` (Facebook and Instagram deliveries), `/mcp` (see `crate::mcp`), the Threads and Meta connect pages and
//! `/media/{name}` (stored post files for platforms that download them).
pub mod account;
pub mod admin;
pub mod ai_compose;
pub mod ai_key;
pub mod ai_settings;
pub mod analytics;
pub mod api_tokens;
pub mod auth;
pub mod automations;
pub mod billing;
pub mod bio;
pub mod broadcasts;
pub mod chat_channels;
pub mod connections;
pub mod contact;
pub mod contacts;
pub mod feeds;
pub mod google;
pub mod health;
pub mod idempotency;
pub mod image;
pub mod inbox;
pub mod inbox_actions;
pub mod labels;
pub mod library;
pub mod linkedin;
pub mod lists;
pub mod mastodon;
pub mod media;
pub mod meta;
pub mod meta_webhook;
pub mod newsletters;
pub mod numbered;
pub mod oauth;
pub mod pages;
pub mod passkeys;
pub mod pinterest;
pub mod posts;
pub mod queue;
pub mod reply_learning;
pub mod reply_setup;
pub mod review;
pub mod review_login;
pub mod short_links;
pub mod social_sets;
pub mod stripe;
pub mod subscribers;
pub mod table;
pub mod tasks;
pub mod team_slugs;
pub mod teams;
pub mod telegram;
pub mod telegram_webhook;
pub mod testimonials;
pub mod threads;
pub mod threads_webhook;
pub mod tiktok;
pub mod uploads;
pub mod views;
pub mod waitlist;
pub mod webhooks;
pub mod x;
pub mod x_inbox;
pub mod youtube;
pub mod youtube_inbox;

use axum::{
    extract::DefaultBodyLimit,
    http::{header, HeaderValue, Method},
    middleware::from_fn_with_state,
    response::IntoResponse,
    routing::get,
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

use crate::{config::Config, mcp, state::AppState};

/// Largest `/v1` and `/auth` request body; a waitlist signup is well under 1 KB.
pub(crate) const MAX_BODY_BYTES: usize = 4096;
/// Passkey bodies carry an attestation or assertion, which can run past 4 KiB.
const MAX_PASSKEY_BODY_BYTES: usize = 16 * 1024;
/// 50 sign-up domains can pass 4 KiB.
const MAX_ADMIN_BODY_BYTES: usize = 16 * 1024;
const MAX_AUTOMATION_BODY_BYTES: usize = 32 * 1024;
/// A contact message, or a draft for AI writing help, of 5000 characters can pass 4 KiB.
const MAX_CONTACT_BODY_BYTES: usize = 32 * 1024;
/// A post group carries a body and media per platform, a post a thread of up to 26 posts;
/// `/mcp` takes the same.
pub(crate) const MAX_GROUP_BODY_BYTES: usize = 64 * 1024;
/// A newsletter body of 20000 characters, each up to 4 bytes and some escaped.
const MAX_NEWSLETTER_BODY_BYTES: usize = 128 * 1024;
/// A bulk inbox change names up to 200 items, each a UUID: about 8 KB.
const MAX_BULK_BODY_BYTES: usize = 16 * 1024;
/// 2000 contacts with a handle, a name, an email and 20 tags each; the web app caps its CSV at
/// 1 MB, which a JSON array can grow past.
const MAX_CONTACTS_BODY_BYTES: usize = 4 * 1024 * 1024;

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
        .merge(waitlist::api())
        .merge(admin::api().layer(DefaultBodyLimit::max(MAX_ADMIN_BODY_BYTES)))
        .merge(contact::api().layer(DefaultBodyLimit::max(MAX_CONTACT_BODY_BYTES)))
        .merge(account::api())
        .merge(teams::api())
        .merge(team_slugs::api())
        .merge(api_tokens::api())
        .merge(billing::api())
        .merge(bio::api())
        .merge(ai_key::api())
        // A reply setup holds 2000 characters of instructions and 30 rules of 200.
        .merge(ai_settings::api().layer(DefaultBodyLimit::max(MAX_GROUP_BODY_BYTES)))
        .merge(ai_compose::api().layer(DefaultBodyLimit::max(MAX_CONTACT_BODY_BYTES)))
        .merge(stripe::api())
        .merge(webhooks::api())
        .merge(chat_channels::api())
        .merge(connections::api())
        .merge(meta::api())
        .merge(pinterest::api())
        .merge(tiktok::api())
        .merge(telegram::api())
        .merge(social_sets::api())
        .merge(queue::api())
        .merge(posts::api().layer(DefaultBodyLimit::max(MAX_GROUP_BODY_BYTES)))
        .merge(posts::groups_api().layer(DefaultBodyLimit::max(MAX_GROUP_BODY_BYTES)))
        // 5000 characters of page details can pass 4 KiB.
        .merge(pages::api().layer(DefaultBodyLimit::max(MAX_GROUP_BODY_BYTES)))
        .merge(image::api())
        .merge(subscribers::api())
        .merge(idempotency::api())
        .merge(lists::api())
        .merge(labels::api())
        .merge(review::api())
        .merge(short_links::api())
        .merge(library::media_api())
        // A raw file body, streamed and capped by `Media::put_stream`, not by a body limit.
        .merge(uploads::api())
        .merge(library::snippets_api().layer(DefaultBodyLimit::max(MAX_CONTACT_BODY_BYTES)))
        // A URL of 2048 characters and a template of 2000 can pass 4 KiB.
        .merge(feeds::api().layer(DefaultBodyLimit::max(MAX_CONTACT_BODY_BYTES)))
        .merge(inbox::api().layer(DefaultBodyLimit::max(MAX_BULK_BODY_BYTES)))
        .merge(inbox_actions::api())
        .merge(x_inbox::api())
        .merge(youtube_inbox::api())
        .merge(contacts::api().layer(DefaultBodyLimit::max(MAX_CONTACTS_BODY_BYTES)))
        .merge(broadcasts::api().layer(DefaultBodyLimit::max(MAX_CONTACT_BODY_BYTES)))
        .merge(newsletters::api().layer(DefaultBodyLimit::max(MAX_NEWSLETTER_BODY_BYTES)))
        .merge(analytics::api())
        .merge(views::api())
        .merge(testimonials::api())
        // A title and a note of 5000 characters can pass 4 KiB.
        .merge(tasks::api().layer(DefaultBodyLimit::max(MAX_CONTACT_BODY_BYTES)))
        // Two DM texts of 1000 graphemes can pass 4 KiB.
        .merge(automations::api().layer(DefaultBodyLimit::max(MAX_AUTOMATION_BODY_BYTES)))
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
fn panic_response(panic: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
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
    let (auth_api, mut auth_doc) = auth::api().split_for_parts();
    for item in auth_doc.paths.paths.values_mut() {
        item.servers = Some(vec![Server::new("/")]);
    }
    doc.merge(auth_doc);
    let components = doc.components.get_or_insert_default();
    components.add_security_scheme(
        "session",
        SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(auth::SESSION_COOKIE))),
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

fn routes(state: AppState) -> Router<AppState> {
    let (v1, auth_api, doc) = documented();
    Router::new()
        .merge(health::routes())
        .merge(
            auth::routes()
                .merge(auth_api)
                .merge(google::routes())
                .merge(review_login::routes())
                .layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .merge(passkeys::routes().layer(DefaultBodyLimit::max(MAX_PASSKEY_BODY_BYTES)))
        .merge(threads::routes())
        .merge(linkedin::routes())
        .merge(youtube::routes())
        .merge(pinterest::routes())
        .merge(mastodon::routes())
        .merge(tiktok::routes())
        .merge(x::routes())
        .merge(meta::routes())
        .merge(meta_webhook::routes())
        .merge(telegram_webhook::routes())
        .merge(threads_webhook::routes())
        .merge(stripe::routes())
        .merge(media::routes())
        .nest(
            "/v1",
            // Inside the idempotency layer, which must see a 5xx (and free its key) rather than a panic.
            v1.layer(CatchPanicLayer::custom(panic_response))
                .layer(from_fn_with_state(state.clone(), idempotency::layer))
                .layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route("/openapi.json", get(move || async move { Json(doc) }))
        // brain is an API, never a page: no crawler should index any of it. The header keeps a
        // URL that was already indexed from being read again; robots.txt is for the rest.
        .route(
            "/robots.txt",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "User-agent: *\nDisallow: /\n",
                )
            }),
        )
        // MCP sign-in: metadata, client registration, the token endpoint and the consent answer.
        .merge(mcp::oauth::routes().layer(DefaultBodyLimit::max(MAX_BODY_BYTES)))
        .merge(
            Router::new()
                .nest_service("/mcp", mcp::service(&state))
                .route_layer(from_fn_with_state(state.clone(), mcp::auth::layer)),
        )
}

/// The layers every answer passes through, whoever answers: panics become a 500, CORS, the
/// request span, HSTS, noindex and JSON compression. Outermost, so the front router
/// (`socialreins-brain-laravel`) puts the same layers around Laravel's own routes.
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
            header::HeaderName::from_static(teams::TEAM_HEADER),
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

/// Every route, with the old handlers, and no outer layers (`wrap`). The front router answers the
/// paths it has moved and sends the rest here.
pub fn bare(state: AppState, _config: &Config) -> Router {
    routes(state.clone()).with_state(state)
}

/// Builds the router the front installs (tests only: the `brain` binary never sets one).
pub type Front = fn(AppState, &Config) -> Router;

static FRONT: std::sync::OnceLock<Front> = std::sync::OnceLock::new();

/// Makes `router` build `front` instead of the old router, so the whole request suite can run
/// against the Laravel front router. Set once, before the first request.
pub fn install_front(front: Front) {
    let _ = FRONT.set(front);
}

pub fn router(state: AppState, config: &Config) -> Router {
    match FRONT.get() {
        Some(front) => front(state, config),
        None => wrap(bare(state, config), config),
    }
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
