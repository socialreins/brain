//! Routes of `subscribers`.
use crate::http::{handlers::subscribers, middleware::flow::Flow};

super::endpoints! {
    get "/v1/subscribers", Flow::V1, crate::http::limits::MAX_BODY_BYTES => subscribers::list;
    post "/v1/public/pages/{code}/subscribe", Flow::V1, crate::http::limits::MAX_BODY_BYTES => subscribers::subscribe;
    post "/v1/public/newsletter/verify", Flow::V1, crate::http::limits::MAX_BODY_BYTES => subscribers::verify;
    post "/v1/public/newsletter/unsubscribe", Flow::V1, crate::http::limits::MAX_BODY_BYTES => subscribers::unsubscribe;
    delete "/v1/subscribers/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => subscribers::remove;
}
