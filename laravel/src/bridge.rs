//! The old handlers' extractors, used from Laravel handlers.
//!
//! brain's own extractors (`CurrentUser`, `InTeam`, `Actor`, ...) read the session or token from the
//! request and the database through `AppState`, and answer `401`, `403` or `404` with brain's own
//! JSON. `Old<E>` runs one of them unchanged, so a moved handler keeps the same rejections.
//! `AppState` reaches it through a request extension that the front router sets (`app::front`).
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use socialreins_brain::state::AppState;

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
