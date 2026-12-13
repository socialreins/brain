//! Routes of `lists`.
use crate::http::{handlers::lists, middleware::flow::Flow};

super::endpoints! {
    get "/v1/lists", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::list;
    get "/v1/lists/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::show;
    post "/v1/lists", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::create;
    patch "/v1/lists/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::rename;
    post "/v1/lists/{id}/playlists/{account_id}/retry", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::retry_playlist;
    delete "/v1/lists/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::destroy;
    post "/v1/lists/{id}/posts", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::add;
    delete "/v1/lists/{id}/posts/{post_id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::remove;
    put "/v1/lists/{id}/order", Flow::V1, crate::http::limits::MAX_BODY_BYTES => lists::reorder;
}
