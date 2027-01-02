//! The session, team and token reads that answer for the signed-in caller.
use crate::http::{
    handlers::{api_tokens, auth, teams, waitlist},
    limits::MAX_BODY_BYTES,
    middleware::flow::Flow,
};
use crate::modules::billing::handlers as billing;

super::endpoints! {
    get "/v1/waitlist/count", Flow::V1, MAX_BODY_BYTES => waitlist::count;
    get "/auth/me", Flow::Plain, MAX_BODY_BYTES => auth::me;
    get "/v1/me", Flow::V1, MAX_BODY_BYTES => api_tokens::me;
    get "/v1/teams", Flow::V1, MAX_BODY_BYTES => teams::list;
    get "/v1/team", Flow::V1, MAX_BODY_BYTES => teams::show;
    get "/v1/team/members", Flow::V1, MAX_BODY_BYTES => teams::members;
    get "/v1/team/invitations", Flow::V1, MAX_BODY_BYTES => teams::invitations;
    get "/v1/team/billing", Flow::V1, MAX_BODY_BYTES => billing::show;
    get "/v1/team/credits", Flow::V1, MAX_BODY_BYTES => billing::credits;
    get "/v1/api-tokens", Flow::V1, MAX_BODY_BYTES => api_tokens::list;
}
