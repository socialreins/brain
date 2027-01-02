//! Routes of `newsletters`.
use crate::http::{handlers::newsletters, middleware::flow::Flow};

super::endpoints! {
    get "/v1/newsletters", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::list;
    get "/v1/newsletters/{id}", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::show;
    post "/v1/newsletters", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::create;
    put "/v1/newsletters/{id}", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::update;
    delete "/v1/newsletters/{id}", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::destroy;
    post "/v1/newsletters/{id}/test", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::test;
    post "/v1/newsletters/{id}/send", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::send;
    post "/v1/newsletters/{id}/cancel", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::cancel;
    post "/v1/newsletters/{id}/resume", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::resume;
    // The same, at an address ad blockers leave alone: Fanboy's Annoyance List has
    // `/v1/newsletters/*`. The web app uses these; the ones above stay for API clients.
    get "/v1/mailings/{id}", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::show;
    put "/v1/mailings/{id}", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::update;
    delete "/v1/mailings/{id}", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::destroy;
    post "/v1/mailings/{id}/test", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::test;
    post "/v1/mailings/{id}/send", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::send;
    post "/v1/mailings/{id}/cancel", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::cancel;
    post "/v1/mailings/{id}/resume", Flow::V1, crate::http::limits::MAX_NEWSLETTER_BODY_BYTES => newsletters::resume;
}
