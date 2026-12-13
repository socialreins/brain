//! Routes of `inbox`.
use crate::http::{handlers::inbox, middleware::flow::Flow};

super::endpoints! {
    get "/v1/inboxes", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::list;
    get "/v1/inboxes/{id}/items", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::items;
    get "/v1/inboxes/{id}/count", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::count;
    get "/v1/comments/counts", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::comment_counts;
    get "/v1/inbox-items/{id}", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::show_item;
    get "/v1/inbox-items/{id}/conversation", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::conversation;
    get "/v1/inbox-items/{id}/replies", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::item_replies;
    get "/v1/inbox-items/{id}/thread", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::thread;
    get "/v1/reply-jobs/{id}", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::show_reply_job;
    post "/v1/inboxes", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::create;
    put "/v1/inboxes/{id}", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::update;
    delete "/v1/inboxes/{id}", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::destroy;
    patch "/v1/inbox-items/{id}", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::change_item;
    patch "/v1/inbox-items/bulk", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::bulk_change;
    post "/v1/inbox-items/{id}/reply", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::send_reply;
    post "/v1/inbox-items/{id}/reply-jobs", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::queue_reply;
    post "/v1/inbox-items/{id}/check", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::check_item;
    post "/v1/inbox/refresh", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::refresh;
    post "/v1/inbox-items/{id}/gone", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::settle_item_gone;
    post "/v1/inbox-items/{id}/moderate", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::moderate_item;
    post "/v1/inbox-items/{id}/reaction", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::react_item;
    post "/v1/inbox-items/bulk-moderate", Flow::V1, crate::http::limits::MAX_BULK_BODY_BYTES => inbox::bulk_moderate;
}
