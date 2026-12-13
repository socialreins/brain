//! Routes of `webhooks`.
use crate::http::{handlers::webhooks, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/webhook", Flow::V1, crate::http::limits::MAX_BODY_BYTES => webhooks::show;
    put "/v1/team/webhook", Flow::V1, crate::http::limits::MAX_BODY_BYTES => webhooks::set;
    delete "/v1/team/webhook", Flow::V1, crate::http::limits::MAX_BODY_BYTES => webhooks::destroy;
    post "/v1/team/webhook/test", Flow::V1, crate::http::limits::MAX_BODY_BYTES => webhooks::test;
}
