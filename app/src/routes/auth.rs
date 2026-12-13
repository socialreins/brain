//! Routes of `auth`.
use crate::http::{handlers::auth, middleware::flow::Flow};

super::endpoints! {
    patch "/auth/me", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::rename;
    post "/auth/terms", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::accept_terms;
    post "/auth/link", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::request_link;
    post "/auth/link/me", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::request_own_link;
    post "/auth/magic", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::redeem;
    get "/auth/magic/{token}", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::confirm_page;
    post "/auth/logout", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => auth::logout;
}
