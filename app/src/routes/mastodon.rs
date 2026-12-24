//! Routes of `mastodon`.
use crate::http::{handlers::mastodon, middleware::flow::Flow};

super::endpoints! {
    get "/connections/mastodon/redirect", Flow::Plain, 2 * 1024 * 1024 => mastodon::start;
    get "/connect/mastodon/callback/{host}", Flow::Plain, 2 * 1024 * 1024 => mastodon::callback;
}
