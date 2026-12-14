//! The Laravel application and brain's router around it.
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

use crate::{config::Config, state::AppState};
use axum::{
    extract::Request,
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::{
    ConvertEmptyStringsToNull, HandleCors, LimitBody, LimitUploads, SecurityHeaders, SpoofMethods,
    Timeout, TrimStrings, TrustHosts,
};
use laravel::Application;
use tower::ServiceExt;

use crate::bridge::{ForwardedFor, KeepForwarded};

/// The Laravel application with brain's `AppState` registered as a service, so a moved handler
/// takes `Inject<AppState>` and calls the domain code exactly as the old handler did.
pub fn configure(state: AppState, config: &Config) -> ApplicationBuilder {
    Application::configure()
        // Laravel refuses a request whose Host is not the app's own (a 400), so the app is told it is brain.
        .with_env("APP_URL", &config.brain_url)
        // Its database connection (`config::database`) is the same database as the old pool, with the
        // same session settings; brain's `Config` has already read and checked them.
        .with_env("DATABASE_URL", &config.database_url)
        .with_env(
            "DB_MAX_CONNECTIONS",
            config.laravel_max_connections.to_string(),
        )
        .with_env(
            "DATABASE_STATEMENT_TIMEOUT_SECONDS",
            config.database_statement_timeout.to_string(),
        )
        .with_env(
            "DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS",
            config.database_idle_in_transaction_timeout.to_string(),
        )
        .with_services(move |app| {
            crate::providers::register(app, &state);
            app.instance(state.detached());
        })
        // brain is reached by many names (Railway's health check, the private network, a self-hoster's
        // address): no host check, and it builds no absolute URL from the Host header.
        //
        // Laravel's other defaults change a request or an answer that brain's handlers were written
        // for, so they are off (each has a test in `tests/defaults.rs`): it strips `X-Forwarded-For`
        // unless told to trust the proxy (brain's own `ClientIp` decides, from `TRUST_PROXY`), adds
        // security headers and CORS headers (brain's `wrap` sets its own), spoofs methods and trims or
        // nulls input (brain's handlers read the raw body), reads bodies of at most 2 MB (each route
        // has its own limit in `Route::call`) and cuts a handler off after 30 seconds.
        .with_middleware(|middleware, _| {
            middleware
                .remove::<TrustHosts>()
                .remove::<SecurityHeaders>()
                .remove::<HandleCors>()
                .remove::<SpoofMethods>()
                .remove::<TrimStrings>()
                .remove::<ConvertEmptyStringsToNull>()
                .trust_proxies(["*"])
                .append(LimitBody::none())
                .append(LimitUploads::none())
                .append(Timeout::none())
                .append(KeepForwarded);
        })
        .with_routing(|routing, _| {
            routing.routes(crate::routes::register);
        })
        // Brain answers a failure in its own JSON, never Laravel's error page: a panic in a handler is
        // `{"error": "internal_error"}` (what `Route::call` has always answered), any other failure of
        // the framework `{"error": "internal"}`. A route in the old table catches its panic itself.
        .with_errors(|errors, _| {
            errors.respond(|response, error, _request| {
                if error.status() != StatusCode::INTERNAL_SERVER_ERROR {
                    return response;
                }
                let code = if error.to_string().starts_with("panic") {
                    "internal_error"
                } else {
                    "internal"
                };
                laravel::http::Response::from_http(
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(serde_json::json!({ "error": code })),
                    )
                        .into_response(),
                )
            });
        })
}

/// Brain's router: Laravel answers every route, and a path or method it has no route for gets a bare
/// `404` or `405`, as brain has always answered.
///
/// The choice is made here, by one lookup, and not by an axum `Router` of the paths: a router in front
/// of Laravel's would put the path parameters on the request a second time, and a handler's `Path`
/// would then see twice as many.
pub fn compose(laravel: Router, state: AppState) -> Router {
    // The old extractors that handlers use (`bridge::Old`) read `AppState` from here.
    let laravel = laravel.layer(axum::Extension(state));
    let mut methods: BTreeMap<&str, Vec<Method>> = BTreeMap::new();
    for (method, path) in crate::routes::all() {
        methods
            .entry(path)
            .or_default()
            .push(Method::from_bytes(method.as_bytes()).expect("a route with a method"));
    }
    let mut paths = matchit::Router::new();
    for (path, methods) in methods {
        paths.insert(path, methods).expect("one entry per path");
    }
    let paths = Arc::new(paths);
    Router::new().fallback_service(tower::service_fn(move |mut request: Request| {
        let (laravel, paths) = (laravel.clone(), Arc::clone(&paths));
        async move {
            let Ok(found) = paths.at(request.uri().path()) else {
                return Ok(StatusCode::NOT_FOUND.into_response());
            };
            let method = request.method();
            let takes = found
                .value
                .iter()
                .any(|m| m == method || (method == Method::HEAD && m == Method::GET));
            if !takes {
                return Ok(not_allowed(found.value));
            }
            let forwarded: Vec<_> = request
                .headers()
                .get_all("x-forwarded-for")
                .iter()
                .cloned()
                .collect();
            if !forwarded.is_empty() {
                request.extensions_mut().insert(ForwardedFor(forwarded));
            }
            laravel.oneshot(request).await
        }
    }))
}

/// A bare `405` whose `Allow` names the methods of the path (`HEAD` goes with `GET`).
fn not_allowed(methods: &[Method]) -> Response {
    let mut allow: Vec<&str> = Vec::new();
    for method in methods {
        allow.push(method.as_str());
        if method == Method::GET {
            allow.push("HEAD");
        }
    }
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, allow.join(","))],
    )
        .into_response()
}

/// The whole of brain as it is served: Laravel's routes with the outer layers every answer passes
/// through (`http::middleware::wrap`). Must run inside a Tokio runtime that outlives the router.
pub async fn front(state: AppState, config: &Config) -> Result<Router, String> {
    let laravel = configure(state.clone(), config).create();
    laravel
        .boot()
        .await
        .map_err(|e| format!("laravel did not boot: {e}"))?;
    // The scheduler's rounds and the services called outside a request run in its scope.
    let _ = state.laravel.set(laravel.clone());
    Ok(crate::http::middleware::wrap::wrap(
        compose(laravel.into_router(), state),
        config,
    ))
}

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// `front` for callers that are not async (the old request tests build their router in a plain
/// function). The framework boots on a runtime of its own that lives as long as the process.
pub fn front_blocking(state: AppState, config: &Config) -> Router {
    let runtime = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime for the laravel front")
    });
    let config = config.clone();
    std::thread::scope(|scope| {
        scope
            .spawn(|| runtime.block_on(front(state, &config)))
            .join()
            .expect("front thread")
    })
    .expect("front router")
}
