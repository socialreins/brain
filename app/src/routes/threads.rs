//! Routes of `threads`.
use crate::http::{handlers::threads, middleware::flow::Flow};

super::endpoints! {
    get "/connections/threads/redirect", Flow::Plain, 2 * 1024 * 1024 => threads::start;
    get "/connect/threads/callback", Flow::Plain, 2 * 1024 * 1024 => threads::callback;
}
