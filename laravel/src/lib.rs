//! Brain on Laravel Rust (decision 0049). One binary serves two routers: the routes that have moved
//! are answered by the Laravel application (`app`), everything else by the existing brain router,
//! unchanged. A route moves by adding its path to `moved::PATHS` and its handler to `moved::routes`;
//! nothing else about the API, the database or the web app changes.
pub mod app;
pub mod moved;
