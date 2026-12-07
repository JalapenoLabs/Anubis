//! The two discovery documents a client reads before it does anything else.
//!
//! - **Protected Resource Metadata** (RFC 9728) says which authorization server
//!   protects an MCP endpoint and which scopes it understands. Each declared
//!   resource has its own, at the path-suffixed well-known URI the MCP
//!   specification tries first (`/.well-known/oauth-protected-resource/mcp`,
//!   `/.well-known/oauth-protected-resource/mcp/operator`), and the default
//!   resource's is also served at the root one a client falls back to.
//! - **Authorization Server Metadata** (RFC 8414) says where to authorize,
//!   exchange, register, revoke, and start a device authorization (RFC 8628
//!   section 4), and what this server supports.
//!
//! Four of its fields decide how Claude and Codex register, and all four have
//! to be present or both fall back to Dynamic Client Registration:
//! `client_id_metadata_document_supported`, `"none"` among the token
//! endpoint's authentication methods, `S256` as the only challenge method (a
//! client refuses to proceed without it), and
//! `authorization_response_iss_parameter_supported`, which this server backs
//! by sending `iss` on every authorization response.

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::response::IntoResponse;
use serde_json::json;

use crate::oauth_server::client::GrantType;
use crate::oauth_server::{Server, pkce};

/// How long a client may cache either document.
///
/// An hour: the documents change when the application deploys a new scope,
/// and a client reading a stale list only asks for less than it could.
const METADATA_CACHE: &str = "public, max-age=3600";

/// `GET /.well-known/oauth-protected-resource[/<path>]`, for the resource the
/// route's handle protects.
pub(crate) async fn protected_resource(State(server): State<Server>) -> impl IntoResponse {
    (
        [(CACHE_CONTROL, METADATA_CACHE)],
        Json(json!({
            "resource": server.resource(),
            "authorization_servers": [server.issuer()],
            "scopes_supported": server.scopes().names(),
            "bearer_methods_supported": ["header"],
        })),
    )
}

/// `GET /.well-known/oauth-authorization-server`.
///
/// `scopes_supported` is every scope some resource offers, in declaration
/// order and named once: this server issues them all, and which resource a
/// scope belongs to is what each resource's own document says.
pub(crate) async fn authorization_server(State(server): State<Server>) -> impl IntoResponse {
    let issuer = server.issuer();
    let mut scopes_supported: Vec<&str> = Vec::new();
    for resource in server.resources() {
        for scope in resource.declared.scopes().all() {
            if !scopes_supported.contains(&scope.name.as_str()) {
                scopes_supported.push(&scope.name);
            }
        }
    }

    (
        [(CACHE_CONTROL, METADATA_CACHE)],
        Json(json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/oauth/authorize"),
            "token_endpoint": format!("{issuer}/oauth/token"),
            "registration_endpoint": format!("{issuer}/oauth/register"),
            "revocation_endpoint": format!("{issuer}/oauth/revoke"),
            "device_authorization_endpoint": format!("{issuer}/oauth/device_authorization"),
            "scopes_supported": scopes_supported,
            "response_types_supported": ["code"],
            "response_modes_supported": ["query"],
            "grant_types_supported": GrantType::ALL.map(GrantType::as_str),
            "token_endpoint_auth_methods_supported": ["none"],
            "revocation_endpoint_auth_methods_supported": ["none"],
            "code_challenge_methods_supported": [pkce::METHOD],
            "client_id_metadata_document_supported": true,
            "authorization_response_iss_parameter_supported": true,
        })),
    )
}
