//! The service's own routes.
use crate::http::{handlers::system, middleware::flow::Flow};

super::endpoints! {
    get "/health", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::health;
    get "/v1/modules", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::modules;
    get "/version", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::version;
    get "/robots.txt", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::robots;
    get "/favicon.ico", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::favicon;
    get "/icon.svg", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::icon;
    get "/openapi.json", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => system::openapi;
}
