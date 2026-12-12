//! The Laravel application, and the front router that sends each path to it or to the old brain.
use axum::Router;
use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use socialreins_brain::state::AppState;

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
