//! The bearer layer in front of `/mcp`: the same API tokens and per-token limit as `/v1`, never
//! a session cookie. A 401 names the OAuth metadata (`oauth`) so a client can sign in. Hands the
//! tools the `Actor` through the request extensions.
//!
//! The token comes from the `Authorization: Bearer` header only. A token in an address
//! (`/mcp/sr_...`) is not accepted, so a token never has to be kept in a URL or a shareable
//! connector address.
use axum::{
    extract::Request,
    http::{header, HeaderValue, StatusCode},
    response::Response,
};

use crate::{http::handlers::api_tokens::Actor, state::AppState};

/// The `WWW-Authenticate` value that points an MCP client at the OAuth metadata.
fn challenge(meta: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!("Bearer resource_metadata=\"{meta}\"")).ok()
}

/// The layer itself, for a caller that has no `Next` (the route table, `mcp::table`).
pub async fn run<F, Fut>(app: &AppState, mut req: Request, next: F) -> Response
where
    F: FnOnce(Request) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    let auth = req.headers().get(header::AUTHORIZATION).cloned();
    match Actor::from_bearer(app, auth.as_ref()).await {
        Ok(a) => {
            req.extensions_mut().insert(a);
            next(req).await
        }
        Err(res) => {
            let mut res = *res;
            if res.status() == StatusCode::UNAUTHORIZED {
                let h = res.headers_mut();
                // Where an MCP client finds how to sign in (the MCP authorization spec).
                let meta =
                    crate::http::handlers::mcp_oauth::resource_metadata_url(&app.site.brain_url);
                if let Some(v) = challenge(&meta) {
                    h.insert(header::WWW_AUTHENTICATE, v);
                }
            }
            res
        }
    }
}

#[cfg(test)]
mod tests {
    use super::challenge;

    #[test]
    fn the_challenge_names_the_oauth_metadata_and_refuses_a_bad_header() {
        let v = challenge("https://brain.example.com/.well-known/oauth-protected-resource/mcp")
            .unwrap();
        assert_eq!(
            v.to_str().unwrap(),
            "Bearer resource_metadata=\"https://brain.example.com/.well-known/oauth-protected-resource/mcp\""
        );
        assert!(challenge("https://brain.example.com/\r\n").is_none());
    }
}
