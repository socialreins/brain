//! Routes of `youtube`.
use crate::http::{handlers::youtube, middleware::flow::Flow};

super::endpoints! {
    get "/connections/youtube/redirect", Flow::Plain, 2 * 1024 * 1024 => youtube::start;
    get "/connect/youtube/callback", Flow::Plain, 2 * 1024 * 1024 => youtube::callback;
}
