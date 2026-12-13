//! Routes of `testimonials`.
use crate::http::{handlers::testimonials, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/testimonials/{team}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => testimonials::wall;
    get "/v1/testimonials", Flow::V1, crate::http::limits::MAX_BODY_BYTES => testimonials::index;
    post "/v1/testimonials", Flow::V1, crate::http::limits::MAX_BODY_BYTES => testimonials::create;
    patch "/v1/testimonials/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => testimonials::update;
    delete "/v1/testimonials/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => testimonials::destroy;
    post "/v1/public/testimonials/{team}/report", Flow::V1, crate::http::limits::MAX_BODY_BYTES => testimonials::report_wall;
}
