//! Routes of `account`.
use crate::http::{handlers::account, middleware::flow::Flow};

super::endpoints! {
    post "/v1/account/export", Flow::V1, crate::http::limits::MAX_BODY_BYTES => account::export;
    delete "/v1/account", Flow::V1, crate::http::limits::MAX_BODY_BYTES => account::destroy;
}
