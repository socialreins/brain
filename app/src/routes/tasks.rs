//! Routes of `tasks`.
use crate::http::{handlers::tasks, middleware::flow::Flow};

super::endpoints! {
    get "/v1/tasks/counts", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => tasks::counts;
    get "/v1/tasks", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => tasks::index;
    post "/v1/tasks", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => tasks::create;
    patch "/v1/tasks/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => tasks::update;
    delete "/v1/tasks/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => tasks::destroy;
}
