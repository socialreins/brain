//! Routes of `ai_key`.
use crate::http::{handlers::ai_key, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/ai-key", Flow::V1, crate::http::limits::MAX_BODY_BYTES => ai_key::show;
    put "/v1/team/ai-key", Flow::V1, crate::http::limits::MAX_BODY_BYTES => ai_key::set;
    delete "/v1/team/ai-key", Flow::V1, crate::http::limits::MAX_BODY_BYTES => ai_key::destroy;
    post "/v1/team/ai-key/test", Flow::V1, crate::http::limits::MAX_BODY_BYTES => ai_key::test;
}
