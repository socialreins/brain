//! Routes of `telegram`.
use crate::http::{handlers::telegram, middleware::flow::Flow};

super::endpoints! {
    post "/v1/connections/telegram", Flow::V1, crate::http::limits::MAX_BODY_BYTES => telegram::connect_telegram;
    put "/v1/connections/{id}/telegram-inbox", Flow::V1, crate::http::limits::MAX_BODY_BYTES => telegram::set_inbox;
}
