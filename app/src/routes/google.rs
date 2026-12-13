//! Routes of `google`.
use crate::http::{handlers::google, middleware::flow::Flow};

super::endpoints! {
    get "/auth/providers", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => google::providers;
    get "/auth/google/start", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => google::start;
    get "/auth/google/callback", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => google::callback;
}
