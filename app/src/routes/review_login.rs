//! Routes of `review_login`.
use crate::http::{handlers::review_login, middleware::flow::Flow};

super::endpoints! {
    get "/review-login/{token}", Flow::Plain, crate::controllers::MAX_BODY_BYTES => review_login::review_login;
}
