//! Routes of `meta`.
use crate::http::{handlers::meta, middleware::flow::Flow};

super::endpoints! {
    get "/v1/connections/meta/pick", Flow::V1, crate::http::limits::MAX_BODY_BYTES => meta::choices;
    post "/v1/connections/meta/pick", Flow::V1, crate::http::limits::MAX_BODY_BYTES => meta::pick;
    delete "/v1/connections/meta/pick", Flow::V1, crate::http::limits::MAX_BODY_BYTES => meta::cancel;
    get "/connections/meta/redirect", Flow::Plain, 2 * 1024 * 1024 => meta::start;
    get "/connect/meta/callback", Flow::Plain, 2 * 1024 * 1024 => meta::callback;
}
