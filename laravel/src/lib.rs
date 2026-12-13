//! Brain on Laravel Rust (decision 0049): the framework layer in front of the existing brain.
pub mod app;
mod bridge;
mod moved;

/// Makes `controllers::router` build the Laravel front, so brain's own request tests run against it.
pub fn install_front() {
    socialreins_brain::controllers::install_front(app::front_blocking);
}

/// Every (method, path) that Laravel answers, for the tests that check the front router against the old one.
pub fn moved_routes() -> Vec<(String, &'static str)> {
    moved::all()
}
