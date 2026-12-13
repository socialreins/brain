//! The old handlers' extractors, used from Laravel handlers.
//!
//! brain's own extractors (`CurrentUser`, `InTeam`, `Actor`, ...) read the session or token from the
//! request and the database through `AppState`, and answer `401`, `403` or `404` with brain's own
//! JSON. `Old<E>` runs one of them unchanged, so a moved handler keeps the same rejections.
//! `AppState` reaches it through a request extension that the front router sets (`app::front`).
use crate::state::AppState;
use axum::{
    extract::{FromRequest, FromRequestParts, Request},
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
};

/// An old extractor `E` (`FromRequestParts<AppState>`), run for a Laravel handler.
pub struct Old<E>(pub E);

impl<E, S> FromRequestParts<S> for Old<E>
where
    E: FromRequestParts<AppState>,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        let Some(state) = parts.extensions.get::<AppState>().cloned() else {
            tracing::error!("the front router did not set AppState on the request");
            return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
        };
        E::from_request_parts(parts, &state)
            .await
            .map(Old)
            .map_err(IntoResponse::into_response)
    }
}

/// An old body extractor `E` (`FromRequest<AppState>`: brain's `Body<T>`), run for a Laravel handler.
/// It reads the body, so it is the handler's last argument.
pub struct OldBody<E>(pub E);

impl<E, S> FromRequest<S> for OldBody<E>
where
    E: FromRequest<AppState>,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, _: &S) -> Result<Self, Response> {
        let Some(state) = req.extensions().get::<AppState>().cloned() else {
            tracing::error!("the front router did not set AppState on the request");
            return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
        };
        E::from_request(req, &state)
            .await
            .map(OldBody)
            .map_err(IntoResponse::into_response)
    }
}

/// The `X-Forwarded-For` values a request came with. Laravel's kernel removes the forwarded
/// headers from a request whose peer it does not know (a request with no socket address, as in
/// brain's tests; a real connection always has one, and a trusted peer keeps them), while brain's own
/// `ClientIp` decides for itself whether to believe them (`TRUST_PROXY`). The front router
/// (`app::compose`) keeps them here and [`KeepForwarded`] puts them back.
#[derive(Clone)]
pub struct ForwardedFor(pub Vec<axum::http::HeaderValue>);

/// Puts back what [`ForwardedFor`] kept.
pub struct KeepForwarded;

impl laravel::http::Middleware for KeepForwarded {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: laravel::http::Next,
    ) -> laravel::Result<laravel::http::Response> {
        let Some(kept) = request.extension::<ForwardedFor>().cloned() else {
            return Ok(next.run(request).await);
        };
        let mut request = request.into_http();
        if !request.headers().contains_key("x-forwarded-for") {
            for value in kept.0 {
                request.headers_mut().append("x-forwarded-for", value);
            }
        }
        Ok(next.run(laravel::http::Request::from_http(request)).await)
    }
}
