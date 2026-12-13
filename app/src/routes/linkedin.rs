//! Routes of `linkedin`.
use crate::http::{handlers::linkedin, middleware::flow::Flow};

super::endpoints! {
    get "/connections/linkedin/redirect", Flow::Plain, 2 * 1024 * 1024 => linkedin::start;
    get "/connect/linkedin/callback", Flow::Plain, 2 * 1024 * 1024 => linkedin::callback;
}
