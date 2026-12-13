//! Routes of `inbox_actions`.
use crate::http::{handlers::inbox_actions, middleware::flow::Flow};

super::endpoints! {
    get "/v1/inbox-items/{id}/actions", Flow::V1, crate::http::limits::MAX_BODY_BYTES => inbox_actions::list;
    post "/v1/inbox-items/{id}/actions", Flow::V1, crate::http::limits::MAX_BODY_BYTES => inbox_actions::act;
}
