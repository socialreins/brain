//! Routes of `analytics`.
use crate::http::{handlers::analytics, middleware::flow::Flow};

super::endpoints! {
    get "/v1/analytics", Flow::V1, crate::http::limits::MAX_BODY_BYTES => analytics::show;
    get "/v1/analytics/best-times", Flow::V1, crate::http::limits::MAX_BODY_BYTES => analytics::best_times;
}
