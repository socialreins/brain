//! The route table of the Laravel front (decision 0049): every route that has moved to Laravel's
//! router, with the old handler it calls.
//!
//! Each controller lists its moved routes in a `table()` function (`Route::get("/posts", V1, list)`)
//! and `moved()` collects them. The Laravel crate registers each one on its own router and calls
//! [`Route::call`]. `call` puts back what the old router put around the handler, so the answer is the
//! same byte for byte: the body limit, the `/v1` prefix the old `nest` stripped, the idempotency
//! middleware and the catch-panic layer inside it. A route leaves the old router when its entry is here
//! and the old router is deleted once every entry is.
use std::{convert::Infallible, future::Future, panic::AssertUnwindSafe, pin::Pin, sync::Arc};

use axum::{
    extract::{DefaultBodyLimit, Request},
    handler::Handler,
    http::{Method, Uri},
    response::Response,
};
use futures_util::FutureExt;
use tower::{service_fn, ServiceBuilder, ServiceExt as _};

use super::{idempotency, panic_response};
use crate::state::AppState;

type Call =
    dyn Fn(AppState, Request) -> Pin<Box<dyn Future<Output = Response> + Send>> + Send + Sync;

/// What the old router put around a route's handler.
#[derive(Clone, Copy, Debug)]
pub enum Flow {
    /// Under `/v1`: the prefix is stripped before the handler sees the path (as `nest` did), the
    /// body is limited, the idempotency middleware runs and a panic becomes a 500 inside it.
    V1 { limit: usize },
    /// Anywhere else: only the body limit (the outer layers are `wrap`'s, the same for every route).
    Plain { limit: usize },
}

/// `/v1` with the default body limit (4 KiB): every `/v1` route that has no limit of its own.
pub const V1: Flow = Flow::V1 {
    limit: super::MAX_BODY_BYTES,
};

/// Outside `/v1` (sign-in, connect pages, webhooks) with the default body limit.
pub const PLAIN: Flow = Flow::Plain {
    limit: super::MAX_BODY_BYTES,
};

/// Outside `/v1` on a route with no body limit layer of its own: axum'"'"'s own default of 2 MiB (webhooks, connect pages, media).
pub const OPEN: Flow = Flow::Plain {
    limit: 2 * 1024 * 1024,
};

/// Outside `/v1` with a body limit of its own.
pub const fn plain(limit: usize) -> Flow {
    Flow::Plain { limit }
}

/// `/v1` with a body limit of its own.
pub const fn v1(limit: usize) -> Flow {
    Flow::V1 { limit }
}

/// One method and path, answered by an old handler.
#[derive(Clone)]
pub struct Route {
    pub method: Method,
    pub path: &'static str,
    flow: Flow,
    call: Arc<Call>,
}

impl Route {
    pub fn new<H, T>(method: Method, path: &'static str, flow: Flow, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        let call: Arc<Call> = Arc::new(move |state: AppState, req: Request| {
            let handler = handler.clone();
            Box::pin(async move { handler.call(req, state).await })
        });
        Self {
            method,
            path,
            flow,
            call,
        }
    }

    pub fn get<H: Handler<T, AppState>, T: 'static>(
        path: &'static str,
        flow: Flow,
        handler: H,
    ) -> Self {
        Self::new(Method::GET, path, flow, handler)
    }

    pub fn post<H: Handler<T, AppState>, T: 'static>(
        path: &'static str,
        flow: Flow,
        handler: H,
    ) -> Self {
        Self::new(Method::POST, path, flow, handler)
    }

    pub fn put<H: Handler<T, AppState>, T: 'static>(
        path: &'static str,
        flow: Flow,
        handler: H,
    ) -> Self {
        Self::new(Method::PUT, path, flow, handler)
    }

    pub fn patch<H: Handler<T, AppState>, T: 'static>(
        path: &'static str,
        flow: Flow,
        handler: H,
    ) -> Self {
        Self::new(Method::PATCH, path, flow, handler)
    }

    pub fn delete<H: Handler<T, AppState>, T: 'static>(
        path: &'static str,
        flow: Flow,
        handler: H,
    ) -> Self {
        Self::new(Method::DELETE, path, flow, handler)
    }

    /// Runs the handler for `req`, with what the old router put around it.
    pub async fn call(&self, state: AppState, req: Request) -> Response {
        let limit = match self.flow {
            Flow::Plain { limit } | Flow::V1 { limit } => limit,
        };
        // The same layer the old router used, so a handler's `Json` and `Bytes` read the same limit.
        let route = self.clone();
        let service = ServiceBuilder::new()
            .layer(DefaultBodyLimit::max(limit))
            .service(service_fn(move |req: Request| {
                let (route, state) = (route.clone(), state.clone());
                async move { Ok::<_, Infallible>(route.run(state, req).await) }
            }));
        service
            .oneshot(req)
            .await
            .unwrap_or_else(|never| match never {})
    }

    async fn run(&self, state: AppState, req: Request) -> Response {
        match self.flow {
            // A panic is brain's own 500 here, not whatever the router around the handler renders.
            Flow::Plain { .. } => AssertUnwindSafe((self.call)(state, req))
                .catch_unwind()
                .await
                .unwrap_or_else(panic_response),
            Flow::V1 { .. } => {
                let req = strip_prefix(req, "/v1");
                let call = Arc::clone(&self.call);
                let inner = state.clone();
                idempotency::run(&state, req, move |req| async move {
                    AssertUnwindSafe(call(inner, req))
                        .catch_unwind()
                        .await
                        .unwrap_or_else(panic_response)
                })
                .await
            }
        }
    }
}

/// The request as a router nested under `prefix` hands it to its routes: the path without the prefix.
fn strip_prefix(req: Request, prefix: &str) -> Request {
    let (mut parts, body) = req.into_parts();
    if let Some(rest) = parts.uri.path().strip_prefix(prefix) {
        let rest = if rest.is_empty() { "/" } else { rest };
        let path_and_query = match parts.uri.query() {
            Some(query) => format!("{rest}?{query}"),
            None => rest.to_owned(),
        };
        let mut uri = parts.uri.clone().into_parts();
        uri.path_and_query = path_and_query.parse().ok();
        if let Ok(uri) = Uri::from_parts(uri) {
            parts.uri = uri;
        }
    }
    Request::from_parts(parts, body)
}

/// Every moved route, in the order the controllers list them.
pub fn moved() -> Vec<Route> {
    [
        super::bio::table(),
        super::idempotency::table(),
        super::image::table(),
        super::pages::table(),
        super::review::table(),
        super::short_links::table(),
        super::team_slugs::table(),
        super::teams::table(),
        super::testimonials::table(),
        super::ai_key::table(),
        super::ai_settings::table(),
        super::reply_setup::table(),
        super::reply_learning::table(),
        super::chat_channels::table(),
        super::webhooks::table(),
        super::analytics::table(),
        super::views::table(),
        super::labels::table(),
        super::social_sets::table(),
        super::connections::table(),
        super::queue::table(),
        super::tasks::table(),
        super::library::table(),
        super::lists::table(),
        super::feeds::table(),
        super::automations::table(),
        super::broadcasts::table(),
        super::contacts::table(),
        super::inbox::table(),
        super::inbox_actions::table(),
        super::newsletters::table(),
        super::subscribers::table(),
        super::x_inbox::table(),
        super::youtube_inbox::table(),
        super::admin::table(),
        super::meta::table(),
        super::pinterest::table(),
        super::posts::table(),
        super::tiktok::table(),
        super::waitlist::table(),
        super::account::table(),
        super::api_tokens::table(),
        super::contact::table(),
        super::stripe::table(),
        super::ai_compose::table(),
        super::telegram::table(),
        super::uploads::table(),
        super::auth::table(),
        super::google::table(),
        super::review_login::table(),
        super::passkeys::table(),
        super::threads::table(),
        super::linkedin::table(),
        super::youtube::table(),
        super::mastodon::table(),
        super::meta_webhook::table(),
        super::threads_webhook::table(),
        super::telegram_webhook::table(),
        super::media::table(),
        super::x::table(),
        crate::mcp::oauth::table(),
        crate::mcp::table(),
    ]
    .concat()
}
