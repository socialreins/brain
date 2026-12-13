//! Routes of `pinterest`.
use crate::http::{handlers::pinterest, middleware::flow::Flow};

super::endpoints! {
    get "/v1/connections/{id}/pinterest/boards", Flow::V1, crate::http::limits::MAX_BODY_BYTES => pinterest::boards;
    put "/v1/connections/{id}/pinterest", Flow::V1, crate::http::limits::MAX_BODY_BYTES => pinterest::set_default;
    get "/connections/pinterest/redirect", Flow::Plain, 2 * 1024 * 1024 => pinterest::start;
    get "/connect/pinterest/callback", Flow::Plain, 2 * 1024 * 1024 => pinterest::callback;
}
