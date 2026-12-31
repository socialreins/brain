//! Routes of `uploads`.
use crate::http::{handlers::uploads, middleware::flow::Flow};

super::endpoints! {
    post "/v1/uploads", Flow::V1, crate::http::limits::MAX_BODY_BYTES => uploads::create;
    post "/v1/uploads/parts", Flow::V1, crate::http::limits::MAX_BODY_BYTES => uploads::start;
    put "/v1/uploads/{id}/parts/{n}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => uploads::part;
    post "/v1/uploads/{id}/finish", Flow::V1, crate::http::limits::MAX_BODY_BYTES => uploads::finish;
    delete "/v1/uploads/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => uploads::cancel;
}
