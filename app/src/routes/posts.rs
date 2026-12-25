//! Routes of `posts`.
use crate::http::{handlers::posts, middleware::flow::Flow};

super::endpoints! {
    get "/v1/posts", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::list;
    get "/v1/posts/{id}", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::show;
    get "/v1/post-groups/{group_id}", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::show_group;
    get "/v1/posts/{id}/events", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::events;
    post "/v1/posts", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::create;
    post "/v1/post-groups", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::create_group;
    put "/v1/posts/{id}", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::update;
    post "/v1/posts/{id}/publish", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::publish_now;
    put "/v1/posts/{id}/repeat", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::put_repeat;
    delete "/v1/posts/{id}/repeat", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::delete_repeat;
    delete "/v1/posts/{id}", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::destroy;
    post "/v1/post-groups/{group_id}/takedown", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::takedown_group;
    post "/v1/posts/{id}/retry", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::retry_post;
    post "/v1/posts/{id}/cover/retry", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::retry_cover;
    post "/v1/post-groups/{group_id}/retry", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::retry_group;
    post "/v1/posts/{id}/approve", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::approve;
    post "/v1/posts/{id}/reject", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::reject;
    post "/v1/post-groups/{group_id}/approve", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::approve_group;
    post "/v1/post-groups/{group_id}/reject", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::reject_group;
    post "/v1/posts/{id}/metrics/refresh", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => posts::refresh_metrics;
}
