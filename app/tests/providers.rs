//! The groups of services the providers register (`app::providers`) are the very values the
//! state holds, so a handler that takes one from the container sees what the old code saw.
use std::{sync::Arc, time::Duration};

use app::bootstrap;
use app::services::connectors::Connectors;
use app::services::limiters::Limiters;
use app::{config::Config, connect_when_ready, state::AppState};

async fn application() -> (AppState, laravel::Application) {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let app = bootstrap::configure(state.clone(), &config).create();
    app.boot().await.expect("laravel boots");
    (state, app)
}

#[tokio::test]
async fn the_limiters_are_the_states_own() {
    let (state, app) = application().await;
    let limiters = app
        .scope(async || laravel::resolve::<Limiters>().await)
        .await
        .expect("limiters are registered");
    assert!(Arc::ptr_eq(&limiters.login, &state.limiters.login));
    assert!(Arc::ptr_eq(&limiters.post, &state.limiters.post));
}

#[tokio::test]
async fn the_connectors_are_the_states_own() {
    let (state, app) = application().await;
    let connectors = app
        .scope(async || laravel::resolve::<Connectors>().await)
        .await
        .expect("connectors are registered");
    assert_eq!(connectors.providers(), state.connectors.providers());
    // Bluesky and Mastodon connect without an app of ours, Telegram with the team's own bot.
    let open: Vec<_> = connectors
        .providers()
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| name)
        .collect();
    for always in ["bluesky", "mastodon", "telegram"] {
        assert!(open.contains(&always), "{always} is always on");
    }
}

#[tokio::test]
async fn the_site_is_the_states_own() {
    let (state, app) = application().await;
    let site = app
        .scope(async || laravel::resolve::<app::config::site::Site>().await)
        .await
        .expect("the site is registered");
    assert_eq!(site.brain_url, state.site.brain_url);
    assert_eq!(site.trust_proxy, state.site.trust_proxy);
}
