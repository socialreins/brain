//! The MCP server and its OAuth flow.
use crate::http::{
    handlers::{mcp, mcp_oauth},
    limits::{MAX_BODY_BYTES, MAX_GROUP_BODY_BYTES},
    middleware::flow::Flow,
};

super::endpoints! {
    get "/mcp", Flow::Plain, MAX_GROUP_BODY_BYTES => mcp::endpoint;
    post "/mcp", Flow::Plain, MAX_GROUP_BODY_BYTES => mcp::endpoint;
    put "/mcp", Flow::Plain, MAX_GROUP_BODY_BYTES => mcp::endpoint;
    patch "/mcp", Flow::Plain, MAX_GROUP_BODY_BYTES => mcp::endpoint;
    delete "/mcp", Flow::Plain, MAX_GROUP_BODY_BYTES => mcp::endpoint;
    get "/.well-known/oauth-protected-resource", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::resource;
    get "/.well-known/oauth-protected-resource/mcp", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::resource;
    get "/.well-known/oauth-authorization-server", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::server;
    get "/.well-known/openai-apps-challenge", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::openai_challenge;
    post "/oauth/register", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::register;
    post "/oauth/token", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::exchange;
    get "/oauth/clients/{id}", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::client;
    post "/oauth/authorize", Flow::Plain, MAX_BODY_BYTES => mcp_oauth::authorize;
}
