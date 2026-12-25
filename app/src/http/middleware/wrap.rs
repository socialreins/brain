//! The layers every answer passes through: panics become a 500, CORS, the request span, HSTS,
//! noindex and JSON compression.
use axum::{
    extract::Request,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{from_fn, Next},
    response::{IntoResponse, Response},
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

use crate::config::Config;

/// The request span. Logs the path only (no query), with the token in `/auth/magic/{token}`,
/// `/v1/invitations/{token}`, `/v1/public/review/{token}`, `/review-login/{token}`, `/media/{name}`
/// and any old token-bearing `/mcp/{token}` address replaced, so a sign-in, invitation, review
/// login, media link or a token put in an old MCP address never reaches the log.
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
        // Tokens in an MCP address are not accepted (`mcp::auth`); scrub one if a client sends it.
        "/mcp/{token}"
    } else if path.starts_with("/media/") {
        "/media/{name}"
    } else {
        path
    }
}

/// Whether scripts of any site may call `path`: the MCP server and what an MCP client reads and calls
/// to sign in, so a client that runs in a browser works like one on a desktop. None of these looks at
/// a cookie: `/mcp` takes only a Bearer token, which another site's page does not have. The consent
/// page's own calls (`/oauth/clients/{id}`, `/oauth/authorize`) use the session and stay with the site.
fn open_to_browsers(path: &str) -> bool {
    matches!(
        path,
        "/mcp"
            | "/.well-known/oauth-protected-resource"
            | "/.well-known/oauth-protected-resource/mcp"
            | "/.well-known/oauth-authorization-server"
            | "/oauth/register"
            | "/oauth/token"
    )
}

/// CORS for `open_to_browsers`, over what the site's own layer says: any origin, never with cookies.
/// A preflight is answered here, before the token is asked for, since a browser sends none with it.
async fn mcp_cors(req: Request, next: Next) -> Response {
    if !open_to_browsers(req.uri().path()) {
        return next.run(req).await;
    }
    let preflight = req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let asked = req
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .cloned();
    let mut res = if preflight {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h: &mut HeaderMap = res.headers_mut();
    h.remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    if preflight {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, DELETE"),
        );
        // What was asked for: each MCP revision adds headers of its own (`Mcp-Method`, `Mcp-Name`),
        // and `*` would leave `Authorization` out.
        if let Some(asked) = asked {
            h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked);
        }
        h.insert(
            header::VARY,
            HeaderValue::from_static("access-control-request-headers"),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("3600"),
        );
    } else {
        // The 401 says in `WWW-Authenticate` where to sign in; a script cannot read it unless named.
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("www-authenticate, retry-after"),
        );
    }
    res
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
        // `X-Review-Unlock`: a password-protected review link's short-lived unlock token.
        .allow_headers([
            header::CONTENT_TYPE,
            header::HeaderName::from_static(crate::http::handlers::teams::TEAM_HEADER),
            header::HeaderName::from_static(crate::http::handlers::review::UNLOCK_HEADER),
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
        // Outside the site's own rules, which it replaces on the paths any site may call.
        .layer(from_fn(mcp_cors))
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
    use super::{logged_path, open_to_browsers, panic_response};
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
    fn only_the_mcp_server_and_its_sign_in_are_open_to_any_site() {
        for path in ["/mcp", "/oauth/register", "/oauth/token"] {
            assert!(open_to_browsers(path), "{path}");
        }
        for path in [
            "/oauth/authorize",
            "/oauth/clients/1",
            "/auth/me",
            "/v1/posts",
            "/mcp/x",
            "/",
        ] {
            assert!(!open_to_browsers(path), "{path}");
        }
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
