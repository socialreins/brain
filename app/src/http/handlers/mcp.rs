//! `/mcp` and everything under it: the MCP server (`crate::mcp`).
use axum::extract::Request;
use axum::response::Response;

use crate::{bridge::Old, state::AppState};
use axum::extract::State;

/// Every method, `/mcp` and below: the bearer layer, then the MCP service.
pub async fn endpoint(Old(State(app)): Old<State<AppState>>, req: Request) -> Response {
    crate::mcp::serve(app, req).await
}
