//! Routes of `chat_channels`.
use crate::http::{handlers::chat_channels, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/chat-channels", Flow::V1, crate::http::limits::MAX_BODY_BYTES => chat_channels::list;
    post "/v1/team/chat-channels", Flow::V1, crate::http::limits::MAX_BODY_BYTES => chat_channels::create;
    patch "/v1/team/chat-channels/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => chat_channels::change;
    delete "/v1/team/chat-channels/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => chat_channels::destroy;
    post "/v1/team/chat-channels/{id}/test", Flow::V1, crate::http::limits::MAX_BODY_BYTES => chat_channels::test;
}
