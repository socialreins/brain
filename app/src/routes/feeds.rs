//! Routes of `feeds`.
use crate::http::{handlers::feeds, middleware::flow::Flow};

super::endpoints! {
    get "/v1/feeds", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => feeds::index;
    get "/v1/feeds/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => feeds::show;
    post "/v1/feeds", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => feeds::create;
    put "/v1/feeds/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => feeds::update;
    delete "/v1/feeds/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => feeds::destroy;
    post "/v1/feeds/{id}/check", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => feeds::check;
}
