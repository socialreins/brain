//! Routes in Laravel's layout (decision 0051): one file per area, each listing its paths with the
//! handler, the body limit and the flow (`/v1` or plain) of every route. `register` gives them to the
//! Laravel router, `all` lists them for the router in front of it (`bootstrap::compose`: a path with
//! another method is a bare 405, a path with none a bare 404) and for the route snapshot.
use laravel::routing::Router;

pub mod bio;
pub mod contact;
pub mod image;
pub mod pages;
pub mod review;
pub mod review_login;
pub mod short_links;
pub mod testimonials;

/// Registers the routes of every area that has moved.
pub fn register(route: &mut Router) {
    contact::register(route);
    review::register(route);
    bio::register(route);
    testimonials::register(route);
    pages::register(route);
    review_login::register(route);
    short_links::register(route);
    image::register(route);
}

/// (method, path) of every route of the areas that have moved.
pub fn all() -> Vec<(String, &'static str)> {
    [
        contact::all(),
        image::all(),
        short_links::all(),
        review_login::all(),
        pages::all(),
        testimonials::all(),
        bio::all(),
        review::all(),
    ]
    .concat()
}

/// The routes of one area: `post "/v1/contact", V1, MAX_BYTES => handlers::contact::send;`.
/// Expands to `register` (the route, with the body limit layer and the flow around the handler)
/// and `all`.
macro_rules! endpoints {
    ($($method:ident $path:literal, $flow:expr, $limit:expr => $handler:path;)+) => {
        pub fn register(route: &mut laravel::routing::Router) {
            $(
                route
                    .$method($path, $handler)
                    .middleware($crate::http::middleware::flow::body_limit($limit))
                    .middleware($crate::http::middleware::flow::flow($flow));
            )+
        }

        pub fn all() -> Vec<(String, &'static str)> {
            vec![$((stringify!($method).to_ascii_uppercase(), $path)),+]
        }
    };
}
pub(crate) use endpoints;
