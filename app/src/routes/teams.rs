//! Routes of `teams`.
use crate::http::{handlers::teams, middleware::flow::Flow};

super::endpoints! {
    get "/v1/invitations/{token}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::preview;
    post "/v1/teams", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::create;
    put "/v1/current-team", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::switch;
    post "/v1/team/utm-preview", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::utm_preview;
    patch "/v1/team", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::rename;
    delete "/v1/team", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::destroy;
    patch "/v1/team/members/{user_id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::set_role;
    delete "/v1/team/members/{user_id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::remove;
    post "/v1/team/invitations", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::invite;
    delete "/v1/team/invitations/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::revoke;
    post "/v1/invitations/{token}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => teams::accept;
}
