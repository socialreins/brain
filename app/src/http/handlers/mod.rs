//! Handlers, one file per area: take the request, check it, call the area's service, answer.
use utoipa::OpenApi;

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
pub mod idempotency;
pub mod image;
pub mod inbox;
pub mod inbox_actions;
pub mod labels;
pub mod library;
pub mod linkedin;
pub mod lists;
pub mod mastodon;
pub mod mcp;
pub mod mcp_oauth;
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

/// The documented routes of the areas that have moved, merged into `/openapi.json`
/// (`http::handlers::api`). Each handler keeps its `#[utoipa::path]`, so the document is the same.
#[derive(OpenApi)]
#[openapi(paths(
    contact::send,
    image::image,
    short_links::resolve,
    short_links::of_post,
    pages::public,
    pages::show,
    pages::save,
    pages::report,
    testimonials::wall,
    testimonials::index,
    testimonials::create,
    testimonials::update,
    testimonials::destroy,
    testimonials::report_wall,
    bio::public,
    bio::go,
    bio::report_bio,
    bio::show,
    bio::save,
    bio::remove,
    review::public,
    review::index,
    review::show,
    review::create,
    review::revoke,
    review::decide,
    review::comment,
    review::reply_to_client
))]
pub struct Documented;
