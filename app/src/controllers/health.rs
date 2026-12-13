use axum::{http::header, response::IntoResponse};

// The SocialReins mark, so brain's own pages (the sign-in confirm page) show it in the tab.
pub const FAVICON_ICO: &[u8] = include_bytes!("../../assets/favicon.ico");
pub const ICON_SVG: &[u8] = include_bytes!("../../assets/icon.svg");

pub fn asset(content_type: &'static str, body: &'static [u8]) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
}
