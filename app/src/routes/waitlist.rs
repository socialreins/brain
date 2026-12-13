//! Routes of `waitlist`.
use crate::http::{handlers::waitlist, middleware::flow::Flow};

super::endpoints! {
    get "/v1/admin/waitlist", Flow::V1, crate::http::limits::MAX_BODY_BYTES => waitlist::admin_list;
    post "/v1/waitlist", Flow::V1, crate::http::limits::MAX_BODY_BYTES => waitlist::join;
    post "/v1/waitlist/verify", Flow::V1, crate::http::limits::MAX_BODY_BYTES => waitlist::verify;
    post "/v1/waitlist/name", Flow::V1, crate::http::limits::MAX_BODY_BYTES => waitlist::set_name;
}
