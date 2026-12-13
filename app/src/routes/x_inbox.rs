//! Routes of `x_inbox`.
use crate::http::{handlers::x_inbox, middleware::flow::Flow};

super::endpoints! {
    get "/v1/connections/{id}/x-inbox", Flow::V1, crate::http::limits::MAX_BODY_BYTES => x_inbox::show;
    put "/v1/connections/{id}/x-inbox", Flow::V1, crate::http::limits::MAX_BODY_BYTES => x_inbox::update;
    post "/v1/connections/{id}/x-inbox/resume", Flow::V1, crate::http::limits::MAX_BODY_BYTES => x_inbox::resume;
    post "/v1/inbox-items/{id}/x-action", Flow::V1, crate::http::limits::MAX_BODY_BYTES => x_inbox::act;
}
