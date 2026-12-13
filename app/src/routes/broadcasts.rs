//! Routes of `broadcasts`.
use crate::http::{handlers::broadcasts, middleware::flow::Flow};

super::endpoints! {
    get "/v1/broadcasts", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::list;
    get "/v1/broadcasts/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::show;
    get "/v1/broadcasts/{id}/recipients", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::recipients;
    post "/v1/broadcasts", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::create;
    put "/v1/broadcasts/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::update;
    delete "/v1/broadcasts/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::destroy;
    post "/v1/broadcasts/{id}/preview", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::preview;
    post "/v1/broadcasts/{id}/send", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::send;
    post "/v1/broadcasts/{id}/cancel", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::cancel;
    post "/v1/broadcasts/{id}/resume", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => broadcasts::resume;
}
