//! Handlers, one file per area: take the request, check it, call the area's service, answer.
use utoipa::OpenApi;

pub mod bio;
pub mod contact;
pub mod image;
pub mod pages;
pub mod review;
pub mod review_login;
pub mod short_links;
pub mod testimonials;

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
