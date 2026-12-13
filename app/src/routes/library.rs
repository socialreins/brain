//! Routes of `library`.
use crate::http::{handlers::library, middleware::flow::Flow};

super::endpoints! {
    get "/v1/media-library", Flow::V1, crate::http::limits::MAX_BODY_BYTES => library::media_index;
    get "/v1/snippets", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => library::snippet_index;
    post "/v1/media-library", Flow::V1, crate::http::limits::MAX_BODY_BYTES => library::media_create;
    patch "/v1/media-library/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => library::media_rename;
    delete "/v1/media-library/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => library::media_destroy;
    post "/v1/snippets", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => library::snippet_create;
    put "/v1/snippets/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => library::snippet_update;
    delete "/v1/snippets/{id}", Flow::V1, crate::http::limits::MAX_CONTACT_BODY_BYTES => library::snippet_destroy;
}
