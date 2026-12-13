//! What every route had around its handler since the first router (`controllers::table::Route::call`):
//! for a `/v1` route the prefix is stripped before the handler sees the path, the `Idempotency-Key` of
//! an API token write is honoured, and a panic is brain's own `{"error": "internal_error"}`. The body
//! limit is not here: it is `body_limit`, a tower layer, because a handler's `Json` and `Bytes` read
//! the limit only from the layer itself.
use std::panic::AssertUnwindSafe;

use axum::{
    extract::{DefaultBodyLimit, Request as AxumRequest},
    http::Uri,
};
use futures_util::FutureExt;
use laravel::{
    http::{layer, middleware, IntoMiddleware, Next, Request, Response},
    prelude::*,
};

use crate::{controllers::panic_response, http::handlers::idempotency, state::AppState};

/// Where a route lives: under `/v1`, or anywhere else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// The prefix is stripped, idempotency runs, a panic is a 500 inside it.
    V1,
    /// Only the catch-panic.
    Plain,
}

/// The body limit of a route, as the layer axum's `Json` and `Bytes` read it from.
pub fn body_limit(bytes: usize) -> impl IntoMiddleware {
    layer(DefaultBodyLimit::max(bytes))
}

#[middleware]
pub async fn flow(state: Inject<AppState>, request: Request, next: Next, flow: Flow) -> Response {
    let request = request.into_http();
    let answer = match flow {
        Flow::Plain => {
            let next = next;
            AssertUnwindSafe(next.run(Request::from_http(request)))
                .catch_unwind()
                .await
                .map(Response::into_http)
                .unwrap_or_else(panic_response)
        }
        Flow::V1 => {
            let request = strip_prefix(request, "/v1");
            idempotency::run(&state, request, move |req: AxumRequest| async move {
                AssertUnwindSafe(next.run(Request::from_http(req)))
                    .catch_unwind()
                    .await
                    .map(Response::into_http)
                    .unwrap_or_else(panic_response)
            })
            .await
        }
    };
    Response::from_http(answer)
}

/// The request as a router nested under `prefix` hands it to its routes: the path without the prefix.
pub(crate) fn strip_prefix(req: AxumRequest, prefix: &str) -> AxumRequest {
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
    AxumRequest::from_parts(parts, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripped(uri: &str) -> String {
        let request = AxumRequest::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .expect("request");
        strip_prefix(request, "/v1").uri().to_string()
    }

    #[test]
    fn the_v1_prefix_goes_and_the_query_stays() {
        assert_eq!(stripped("/v1/contact"), "/contact");
        assert_eq!(
            stripped("/v1/team/members?limit=5"),
            "/team/members?limit=5"
        );
    }

    #[test]
    fn a_bare_prefix_is_the_root() {
        assert_eq!(stripped("/v1"), "/");
    }

    #[test]
    fn a_path_without_the_prefix_is_left_alone() {
        assert_eq!(stripped("/health"), "/health");
    }
}
