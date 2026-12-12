//! The Laravel application, and the front router that sends each path to it or to the old brain.
use std::sync::OnceLock;

use axum::Router;
use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::TrustHosts;
use socialreins_brain::{config::Config, controllers, state::AppState};

use crate::moved;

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
        .with_middleware(|middleware, _| {
            middleware.remove::<TrustHosts>();
        })
        .with_routing(|routing, _| {
            routing.routes(moved::routes);
        })
}

/// Moved paths to Laravel, everything else to `old`. The Laravel router answers only the paths
/// listed in `moved::PATHS`, so an unknown path is still the old router's 404.
pub fn compose(old: Router, laravel: Router) -> Router {
    let mut front = Router::new();
    for path in moved::PATHS {
        front = front.route_service(path, laravel.clone().into_service());
    }
    front.fallback_service(old)
}

/// The whole of brain as the Laravel front serves it: the old routes, the moved paths on Laravel,
/// and the same outer layers around both. Must run inside a Tokio runtime that outlives the router.
pub async fn front(state: AppState, config: &Config) -> Result<Router, String> {
    let laravel = configure(state.clone(), &config.brain_url).create();
    laravel
        .boot()
        .await
        .map_err(|e| format!("laravel did not boot: {e}"))?;
    let old = controllers::bare(state, config);
    Ok(controllers::wrap(
        compose(old, laravel.into_router()),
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
