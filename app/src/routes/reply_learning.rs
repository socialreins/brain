//! Routes of `reply_learning`.
use crate::http::{handlers::reply_learning, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/ai/learning", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::show_team;
    get "/v1/social-sets/{id}/learning", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::show_set;
    patch "/v1/team/ai/learning/lines/{id}", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::update_line;
    delete "/v1/team/ai/learning/lines/{id}", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::destroy_line;
    post "/v1/team/ai/learning/lines/{id}/rule", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::make_rule;
    put "/v1/team/ai/learning/schedule", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::update_schedule;
    post "/v1/team/ai/learning/run", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_learning::run_now;
}
