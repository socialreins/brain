//! Handlers, one file per area: take the request, check it, call the area's service, answer.
use utoipa::OpenApi;

pub mod analytics;
pub mod bio;
pub mod broadcasts;
pub mod chat_channels;
pub mod contact;
pub mod contacts;
pub mod feeds;
pub mod google;
pub mod image;
pub mod inbox_actions;
pub mod labels;
pub mod linkedin;
pub mod lists;
pub mod mastodon;
pub mod media;
pub mod meta;
pub mod meta_webhook;
pub mod newsletters;
pub mod pages;
pub mod pinterest;
pub mod queue;
pub mod review;
pub mod review_login;
pub mod short_links;
pub mod social_sets;
pub mod subscribers;
pub mod tasks;
pub mod telegram;
pub mod telegram_webhook;
pub mod testimonials;
pub mod threads;
pub mod threads_webhook;
pub mod tiktok;
pub mod uploads;
pub mod views;
pub mod webhooks;
pub mod x;
pub mod x_inbox;
pub mod youtube;
pub mod youtube_inbox;

/// The documented routes of the areas that have moved, merged into `/openapi.json`
/// (`controllers::api`). Each handler keeps its `#[utoipa::path]`, so the document is the same.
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
    bio::show,
    bio::save,
    bio::remove,
    review::public,
    review::index,
    review::show,
    review::create,
    review::revoke,
    review::decide
))]
pub struct Documented;
