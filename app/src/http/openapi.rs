//! The OpenAPI document `GET /openapi.json` serves: every documented route of the areas, merged in the
//! order they had before the move (two schemas share a name, so the order decides which one shows).
use axum::Router;
use utoipa::{
    openapi::{
        security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme},
        Server,
    },
    OpenApi,
};
use utoipa_axum::router::OpenApiRouter;

use crate::state::AppState;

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
            crate::modules::billing::handlers::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::ai_key::Doc::openapi(),
        ))
        .merge(OpenApiRouter::with_openapi(
            crate::http::handlers::team_drive::Doc::openapi(),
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
            crate::modules::billing::checkout::Doc::openapi(),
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
