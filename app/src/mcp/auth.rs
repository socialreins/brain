//! The bearer layer in front of `/mcp`: the same API tokens and per-token limit as `/v1`, never
//! a session cookie. A 401 names the OAuth metadata (`oauth`) so a client can sign in. Hands the tools the `Actor` through the request extensions.
//!
//! The token comes from the `Authorization` header, or, for a client that can only be given an
//! address, from the path: `/mcp/sr_...`. It is the same token either way (limits, read-only,
//! set scope and revocation are unchanged); the header wins when both are sent. A token in an
//! address is more likely to be kept than a header, so `logged_path` keeps it out of brain's log.
use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};

use crate::{controllers::api_tokens::Actor, state::AppState};

pub async fn layer(State(app): State<AppState>, req: Request, next: Next) -> Response {
    run(&app, req, move |req| async move { next.run(req).await }).await
}

/// The layer itself, for a caller that has no `Next` (the route table, `mcp::table`).
pub async fn run<F, Fut>(app: &AppState, mut req: Request, next: F) -> Response
where
    F: FnOnce(Request) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    let auth = req
        .headers()
        .get(header::AUTHORIZATION)
        .cloned()
        .or_else(|| in_path(req.uri().path()));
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

/// The token of an address `/mcp/<token>`, as the `Bearer` header it stands for. Only a segment
/// that looks like one of our tokens (`sr_`, no further path) counts.
fn in_path(path: &str) -> Option<HeaderValue> {
    let secret = path.strip_prefix("/mcp/")?.trim_end_matches('/');
    if !secret.starts_with("sr_") || secret.contains('/') {
        return None;
    }
    HeaderValue::from_str(&format!("Bearer {secret}")).ok()
}

#[cfg(test)]
mod tests {
    use super::in_path;

    #[test]
    fn a_token_in_the_address_is_read_and_nothing_else_is() {
        let v = |p| in_path(p).map(|h| h.to_str().unwrap().to_owned());
        assert_eq!(
            v("/mcp/sr_team_live_abc"),
            Some("Bearer sr_team_live_abc".into())
        );
        assert_eq!(
            v("/mcp/sr_team_live_abc/"),
            Some("Bearer sr_team_live_abc".into())
        );
        for none in [
            "/mcp",
            "/mcp/",
            "/mcp/nope",
            "/mcp/sr_x/extra",
            "/v1/sr_team_live_abc",
        ] {
            assert_eq!(v(none), None, "{none}");
        }
    }
}
