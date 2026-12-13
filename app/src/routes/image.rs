//! The public image proxy.
use crate::http::{handlers::image, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/image", Flow::V1, crate::controllers::MAX_BODY_BYTES => image::image;
}
