//! The bearer layer in front of `/mcp`: the same API tokens and per-token limit as `/v1`, never
//! a session cookie. A 401 names the OAuth metadata (`oauth`) so a client can sign in. Hands the tools the `Actor` through the request extensions.
use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};

use crate::{controllers::api_tokens::Actor, state::AppState};

pub async fn layer(State(app): State<AppState>, mut req: Request, next: Next) -> Response {
    let auth = req.headers().get(header::AUTHORIZATION).cloned();
    match Actor::from_bearer(&app, auth.as_ref()).await {
        Ok(a) => {
            req.extensions_mut().insert(a);
            next.run(req).await
        }
        Err(res) => {
            let mut res = *res;
            if res.status() == StatusCode::UNAUTHORIZED {
                let h = res.headers_mut();
                // Where an MCP client finds how to sign in (the MCP authorization spec).
                let meta = super::oauth::resource_metadata_url(&app.brain_url);
                if let Ok(v) =
                    HeaderValue::from_str(&format!("Bearer resource_metadata=\"{meta}\""))
                {
                    h.insert(header::WWW_AUTHENTICATE, v);
                }
            }
            res
        }
    }
}
