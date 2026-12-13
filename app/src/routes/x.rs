//! Routes of `x`.
use crate::http::{handlers::x, middleware::flow::Flow};

super::endpoints! {
    get "/connections/x/redirect", Flow::Plain, 2 * 1024 * 1024 => x::start;
    get "/connect/x/callback", Flow::Plain, 2 * 1024 * 1024 => x::callback;
}
