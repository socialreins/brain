//! Routes of `ai_compose`.
use crate::http::{handlers::ai_compose, middleware::flow::Flow};

super::endpoints! {
    post "/v1/ai/compose", Flow::V1, crate::controllers::MAX_CONTACT_BODY_BYTES => ai_compose::compose;
}
