//! Routes of `review_login`.
use crate::http::{handlers::review_login, middleware::flow::Flow};

super::endpoints! {
    get "/review-login/{token}", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => review_login::review_login;
    post "/auth/review-login", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => review_login::review_password;
}
