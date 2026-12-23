//! Routes of `bio`.
use crate::http::{handlers::bio, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/bio/{handle}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => bio::public;
    get "/v1/public/bio/{handle}/go/{link}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => bio::go;
    post "/v1/public/bio/{handle}/report", Flow::V1, crate::http::limits::MAX_BODY_BYTES => bio::report_bio;
    get "/v1/bio", Flow::V1, crate::http::limits::MAX_BODY_BYTES => bio::show;
    put "/v1/bio", Flow::V1, crate::http::limits::MAX_BODY_BYTES => bio::save;
    delete "/v1/bio", Flow::V1, crate::http::limits::MAX_BODY_BYTES => bio::remove;
}
