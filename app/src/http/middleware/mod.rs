//! What runs around a route: `flow` for the checks every route has (the `/v1` prefix, idempotency,
//! a panic as brain's own 500).
pub mod flow;
pub mod wrap;
