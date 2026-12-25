//! Routes of `review`.
use crate::http::{handlers::review, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/review/{token}", Flow::V1, review::MAX_BODY_BYTES => review::public;
    get "/v1/review-links", Flow::V1, review::MAX_BODY_BYTES => review::index;
    get "/v1/review-links/{id}", Flow::V1, review::MAX_BODY_BYTES => review::show;
    post "/v1/review-links", Flow::V1, review::MAX_BODY_BYTES => review::create;
    delete "/v1/review-links/{id}", Flow::V1, review::MAX_BODY_BYTES => review::revoke;
    post "/v1/public/review/{token}/unlock", Flow::V1, review::MAX_BODY_BYTES => review::unlock;
    post "/v1/public/review/{token}/posts/{item}/decision", Flow::V1, review::MAX_BODY_BYTES => review::decide;
    post "/v1/public/review/{token}/posts/{item}/messages", Flow::V1, review::MAX_BODY_BYTES => review::comment;
    post "/v1/review-links/{id}/posts/{post}/messages", Flow::V1, review::MAX_BODY_BYTES => review::reply_to_client;
}
