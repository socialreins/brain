//! Routes of `media`.
use crate::http::{handlers::media, middleware::flow::Flow};

super::endpoints! {
    get "/media/{name}", Flow::Plain, 2 * 1024 * 1024 => media::serve;
    get "/media/src/{name}", Flow::Plain, 2 * 1024 * 1024 => media::source;
    get "/pictures/{name}", Flow::Plain, 2 * 1024 * 1024 => media::picture;
}
