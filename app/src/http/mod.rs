//! The HTTP layer in Laravel's layout (decision 0051): `handlers` take a request and answer it,
//! `requests` hold what each route accepts and checks, `resources` what it answers, `middleware` is what runs around a route, and
//! `reply` is the shape of brain's JSON answers. Routes are listed in `crate::routes`.
pub mod extract;
pub mod handlers;
pub mod limits;
pub mod middleware;
pub mod openapi;
pub mod reply;
pub mod request;
pub mod requests;
pub mod resources;
pub mod task;
