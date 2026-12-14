//! What a handler asks for besides the request: brain's own state. `State<AppState>` is read from
//! Laravel's container, where `providers` registered it, so a handler needs no extractor of an old
//! router. The other extractors (`CurrentUser`, `InTeam`, `Actor`, `ClientIp`, the numbered ids)
//! sit next to what they read and take the state through `app_of`.
use axum::{
    extract::FromRequestParts,
    http::{request::Parts, StatusCode},
};

use super::reply::{error, Reply};
use crate::state::AppState;

/// The state of the application, as `axum::extract::State` gave it to the old handlers.
pub struct State<T>(pub T);

/// The state of the application the request runs in. A request always runs in one; a missing
/// state is a mistake in how the application was built, answered `500`.
pub async fn app_of() -> Result<AppState, Reply> {
    match laravel::resolve::<AppState>().await {
        Ok(app) => Ok((*app).clone()),
        Err(e) => {
            tracing::error!(error = %e, "the application has no AppState");
            Err(error(StatusCode::INTERNAL_SERVER_ERROR, "internal"))
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for State<AppState> {
    type Rejection = Reply;

    async fn from_request_parts(_: &mut Parts, _: &S) -> Result<Self, Reply> {
        app_of().await.map(State)
    }
}
