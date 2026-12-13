//! Brain on Laravel Rust (decision 0049): the server's router, around the brain library.
pub mod app;
mod bridge;
mod moved;

/// Every (method, path) that Laravel answers, for the tests of the router.
pub fn moved_routes() -> Vec<(String, &'static str)> {
    moved::all()
}
