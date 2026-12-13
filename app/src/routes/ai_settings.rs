//! Routes of `ai_settings`.
use crate::http::{handlers::ai_settings, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/ai", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => ai_settings::show;
    put "/v1/team/ai", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => ai_settings::update;
    post "/v1/inbox-items/{id}/suggestions", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => ai_settings::suggest;
    post "/v1/team/ai/voice", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => ai_settings::write_voice;
}
