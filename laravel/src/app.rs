//! The Laravel application, and the front router that sends each path to it or to the old brain.
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

use axum::{Router, extract::Request, http::Method};
use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::{
    ConvertEmptyStringsToNull, HandleCors, LimitBody, LimitUploads, SecurityHeaders, SpoofMethods,
    Timeout, TrimStrings, TrustHosts,
};
use socialreins_brain::{config::Config, controllers, state::AppState};
use tower::ServiceExt;

use crate::{
    bridge::{ForwardedFor, KeepForwarded},
    moved,
};

/// The Laravel application with brain's `AppState` registered as a service, so a moved handler
/// takes `Inject<AppState>` and calls the domain code exactly as the old handler did.
pub fn configure(state: AppState, brain_url: &str) -> ApplicationBuilder {
    Application::configure()
        // Laravel refuses a request whose Host is not the app's own (a 400), so the app is told it is brain.
        .with_env("APP_URL", brain_url)
        .with_services(move |app| {
            app.instance(state.clone());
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
            routing.routes(moved::routes);
        })
}

/// Moved routes to Laravel, everything else to `old`. A path whose methods are only partly moved
/// sends the others to `old` too, so an unknown path or method is still the old router's answer.
///
/// The choice is made here, by one lookup, and not by an axum `Router` of the moved paths: a router
/// in front of Laravel's would put the path parameters on the request a second time, and a moved
/// handler's `Path` would then see twice as many.
pub fn compose(old: Router, laravel: Router, state: AppState) -> Router {
    // The old extractors that moved handlers use (`bridge::Old`) read `AppState` from here.
    let laravel = laravel.layer(axum::Extension(state));
    let mut methods: BTreeMap<&str, Vec<Method>> = BTreeMap::new();
    for (method, path) in moved::all() {
        methods
            .entry(path)
            .or_default()
            .push(Method::from_bytes(method.as_bytes()).expect("moved route with a method"));
    }
    let mut paths = matchit::Router::new();
    for (path, methods) in methods {
        paths
            .insert(path, methods)
            .expect("one entry per moved path");
    }
    let paths = Arc::new(paths);
    Router::new().fallback_service(tower::service_fn(move |mut request: Request| {
        let (old, laravel, paths) = (old.clone(), laravel.clone(), Arc::clone(&paths));
        async move {
            let moved = paths.at(request.uri().path()).is_ok_and(|found| {
                let method = request.method();
                found
                    .value
                    .iter()
                    .any(|m| m == method || (method == Method::HEAD && m == Method::GET))
            });
            if moved {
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
            } else {
                old.oneshot(request).await
            }
        }
    }))
}

/// The whole of brain as the Laravel front serves it: the old routes, the moved paths on Laravel,
/// and the same outer layers around both. Must run inside a Tokio runtime that outlives the router.
pub async fn front(state: AppState, config: &Config) -> Result<Router, String> {
    let laravel = configure(state.clone(), &config.brain_url).create();
    laravel
        .boot()
        .await
        .map_err(|e| format!("laravel did not boot: {e}"))?;
    let old = controllers::bare(state.clone(), config);
    Ok(controllers::wrap(
        compose(old, laravel.into_router(), state),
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
