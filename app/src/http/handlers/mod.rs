//! Handlers, one file per area: take the request, check it, call the area's service, answer.
use utoipa::OpenApi;

pub mod contact;
pub mod image;

/// The documented routes of the areas that have moved, merged into `/openapi.json`
/// (`controllers::api`). Each handler keeps its `#[utoipa::path]`, so the document is the same.
#[derive(OpenApi)]
#[openapi(paths(contact::send, image::image))]
pub struct Documented;
