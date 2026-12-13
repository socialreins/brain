//! Routes of `automations`.
use crate::http::{handlers::automations, middleware::flow::Flow};

super::endpoints! {
    get "/v1/automations", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::list;
    get "/v1/automations/{id}", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::show;
    get "/v1/automations/{id}/runs", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::runs;
    get "/v1/automations/{id}/misses", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::misses;
    get "/v1/inbox-items/{id}/automations", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::item_verdicts;
    get "/v1/automations/linkedin", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::linkedin;
    post "/v1/automations", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::create;
    put "/v1/automations/{id}", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::update;
    post "/v1/automations/{id}/enable", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::enable;
    post "/v1/automations/{id}/disable", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::disable;
    delete "/v1/automations/{id}", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::destroy;
    post "/v1/automations/{id}/runs/{run_id}/retry", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::retry;
    post "/v1/automations/test", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::test;
    post "/v1/automations/estimate", Flow::V1, crate::http::limits::MAX_AUTOMATION_BODY_BYTES => automations::estimate;
}
