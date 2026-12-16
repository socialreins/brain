//! Routes in Laravel's layout (decision 0051): one file per area, each listing its paths with the
//! handler, the body limit and the flow (`/v1` or plain) of every route. `register` gives them to the
//! Laravel router, `all` lists them for the router in front of it (`bootstrap::compose`: a path with
//! another method is a bare 405, a path with none a bare 404) and for the route snapshot.
use laravel::routing::Router;

pub mod account;
pub mod admin;
pub mod ai_compose;
pub mod ai_key;
pub mod ai_settings;
pub mod analytics;
pub mod api_tokens;
pub mod auth;
pub mod automations;
pub mod bio;
pub mod broadcasts;
pub mod chat_channels;
pub mod connections;
pub mod contact;
pub mod contacts;
pub mod feeds;
pub mod google;
pub mod idempotency;
pub mod identity;
pub mod image;
pub mod inbox;
pub mod inbox_actions;
pub mod labels;
pub mod library;
pub mod linkedin;
pub mod lists;
pub mod mastodon;
pub mod mcp;
pub mod media;
pub mod meta;
pub mod meta_webhook;
pub mod newsletters;
pub mod pages;
pub mod passkeys;
pub mod pinterest;
pub mod posts;
pub mod queue;
pub mod reply_learning;
pub mod reply_setup;
pub mod review;
pub mod review_login;
pub mod self_check;
pub mod short_links;
pub mod social_sets;
pub mod stripe;
pub mod subscribers;
pub mod system;
pub mod tasks;
pub mod team_drive;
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

/// Registers the routes of every area that has moved.
pub fn register(route: &mut Router) {
    account::register(route);
    admin::register(route);
    ai_compose::register(route);
    ai_key::register(route);
    team_drive::register(route);
    ai_settings::register(route);
    analytics::register(route);
    api_tokens::register(route);
    auth::register(route);
    automations::register(route);
    bio::register(route);
    broadcasts::register(route);
    chat_channels::register(route);
    connections::register(route);
    contact::register(route);
    contacts::register(route);
    feeds::register(route);
    google::register(route);
    idempotency::register(route);
    identity::register(route);
    image::register(route);
    inbox::register(route);
    inbox_actions::register(route);
    labels::register(route);
    library::register(route);
    linkedin::register(route);
    lists::register(route);
    mastodon::register(route);
    mcp::register(route);
    media::register(route);
    meta::register(route);
    meta_webhook::register(route);
    newsletters::register(route);
    pages::register(route);
    passkeys::register(route);
    pinterest::register(route);
    posts::register(route);
    queue::register(route);
    reply_learning::register(route);
    reply_setup::register(route);
    review::register(route);
    review_login::register(route);
    self_check::register(route);
    short_links::register(route);
    social_sets::register(route);
    stripe::register(route);
    subscribers::register(route);
    system::register(route);
    tasks::register(route);
    team_slugs::register(route);
    teams::register(route);
    telegram::register(route);
    telegram_webhook::register(route);
    testimonials::register(route);
    threads::register(route);
    threads_webhook::register(route);
    tiktok::register(route);
    uploads::register(route);
    views::register(route);
    waitlist::register(route);
    webhooks::register(route);
    x::register(route);
    x_inbox::register(route);
    youtube::register(route);
    youtube_inbox::register(route);
}

/// (method, path) of every route of the areas that have moved.
pub fn all() -> Vec<(String, &'static str)> {
    [
        account::all(),
        admin::all(),
        ai_compose::all(),
        ai_key::all(),
        team_drive::all(),
        ai_settings::all(),
        analytics::all(),
        api_tokens::all(),
        auth::all(),
        automations::all(),
        bio::all(),
        broadcasts::all(),
        chat_channels::all(),
        connections::all(),
        contact::all(),
        contacts::all(),
        feeds::all(),
        google::all(),
        idempotency::all(),
        identity::all(),
        image::all(),
        inbox::all(),
        inbox_actions::all(),
        labels::all(),
        library::all(),
        linkedin::all(),
        lists::all(),
        mastodon::all(),
        mcp::all(),
        media::all(),
        meta::all(),
        meta_webhook::all(),
        newsletters::all(),
        pages::all(),
        passkeys::all(),
        pinterest::all(),
        posts::all(),
        queue::all(),
        reply_learning::all(),
        reply_setup::all(),
        review::all(),
        review_login::all(),
        self_check::all(),
        short_links::all(),
        social_sets::all(),
        stripe::all(),
        subscribers::all(),
        system::all(),
        tasks::all(),
        team_slugs::all(),
        teams::all(),
        telegram::all(),
        telegram_webhook::all(),
        testimonials::all(),
        threads::all(),
        threads_webhook::all(),
        tiktok::all(),
        uploads::all(),
        views::all(),
        waitlist::all(),
        webhooks::all(),
        x::all(),
        x_inbox::all(),
        youtube::all(),
        youtube_inbox::all(),
    ]
    .concat()
}

/// The routes of one area: `post "/v1/contact", V1, MAX_BYTES => handlers::contact::send;`.
/// Expands to `register` (the route, with the body limit layer and the flow around the handler)
/// and `all`.
macro_rules! endpoints {
    ($($method:ident $path:literal, $flow:expr, $limit:expr => $handler:path;)+) => {
        pub fn register(route: &mut laravel::routing::Router) {
            $(
                route
                    .$method($path, $handler)
                    .middleware($crate::http::middleware::flow::body_limit($limit))
                    .middleware($crate::http::middleware::flow::flow($flow));
            )+
        }

        pub fn all() -> Vec<(String, &'static str)> {
            vec![$((stringify!($method).to_ascii_uppercase(), $path)),+]
        }
    };
}
pub(crate) use endpoints;
