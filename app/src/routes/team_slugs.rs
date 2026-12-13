//! Routes of `team_slugs`.
use crate::http::{handlers::team_slugs, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/team-slugs/{slug}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_slugs::address;
    get "/v1/slugs/check", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_slugs::check;
    patch "/v1/team/slug", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_slugs::change;
}
