//! Routes of `tiktok`.
use crate::http::{handlers::tiktok, middleware::flow::Flow};

super::endpoints! {
    get "/v1/connections/{id}/tiktok", Flow::V1, crate::http::limits::MAX_BODY_BYTES => tiktok::creator;
    get "/connections/tiktok/redirect", Flow::Plain, 2 * 1024 * 1024 => tiktok::start;
    get "/connect/tiktok/callback", Flow::Plain, 2 * 1024 * 1024 => tiktok::callback;
}
