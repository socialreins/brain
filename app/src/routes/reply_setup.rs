//! Routes of `reply_setup`.
use crate::http::{handlers::reply_setup, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/ai/reply-setup", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_setup::show_team;
    get "/v1/social-sets/{id}/reply-setup", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_setup::show_set;
    get "/v1/team/ai/reply-setup/preview", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_setup::preview;
    put "/v1/team/ai/reply-setup", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_setup::update_team;
    put "/v1/social-sets/{id}/reply-setup", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_setup::update_set;
    delete "/v1/social-sets/{id}/reply-setup", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => reply_setup::destroy_set;
}
