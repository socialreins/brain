//! Routes of `team_drive`.
use crate::http::{handlers::team_drive, middleware::flow::Flow};

super::endpoints! {
    get "/v1/team/media-drive", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_drive::show;
    put "/v1/team/media-drive", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_drive::set;
    delete "/v1/team/media-drive/connection", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_drive::disconnect;
    get "/v1/team/media-drive/picker", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_drive::picker;
    post "/v1/team/media-drive/files", Flow::V1, crate::http::limits::MAX_BODY_BYTES => team_drive::resolve;
    get "/connections/drive/redirect", Flow::Plain, 2 * 1024 * 1024 => team_drive::start;
    get "/connect/drive/callback", Flow::Plain, 2 * 1024 * 1024 => team_drive::callback;
}
