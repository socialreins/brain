//! `/mcp` and everything under it: the MCP server (`crate::mcp`).
use crate::http::extract::State;
use axum::extract::Request;
use axum::response::Response;

use crate::state::AppState;

/// Every method, `/mcp` and below: the bearer layer, then the MCP service.
pub async fn endpoint(State(app): State<AppState>, req: Request) -> Response {
    crate::mcp::serve(app, req).await
}
