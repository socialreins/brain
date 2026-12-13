//! Routes of `short_links`.
use crate::http::{handlers::short_links, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/short-links/{code}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => short_links::resolve;
    get "/v1/posts/{id}/short-links", Flow::V1, crate::http::limits::MAX_BODY_BYTES => short_links::of_post;
}
