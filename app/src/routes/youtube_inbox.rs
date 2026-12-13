//! Routes of `youtube_inbox`.
use crate::http::{handlers::youtube_inbox, middleware::flow::Flow};

super::endpoints! {
    get "/v1/connections/{id}/youtube-inbox", Flow::V1, crate::http::limits::MAX_BODY_BYTES => youtube_inbox::show;
    put "/v1/connections/{id}/youtube-inbox", Flow::V1, crate::http::limits::MAX_BODY_BYTES => youtube_inbox::update;
    post "/v1/connections/{id}/youtube-inbox/resume", Flow::V1, crate::http::limits::MAX_BODY_BYTES => youtube_inbox::resume;
}
