//! Running one of the application's own routes as a tool's caller.
//!
//! An operator tool that triggers an operator action should run the route
//! that action already has, under that route's guards, validation, and audit,
//! rather than restate its rules. [`ToolCall::dispatch`] sends a request
//! through the routes the application handed the registry
//! ([`super::Registry::routes`]), in process, as the person the connected
//! client acts for: the request carries a [`ConnectedClient`], which
//! [`crate::auth::CurrentUser`] and every guard built on it admit in place of a
//! session. See [`crate::oauth_server::ConnectedClient`] for why nothing
//! outside the process can put one on a request.
//!
//! The dispatched request carries what the tool call's own request carried
//! and a route reads: its request id, so the route's audit events and logs
//! tie back to the MCP request; where the request came from, so an audit row
//! names the client's address and a rate limit charges it; and the session
//! store, so an operator route that signs an account out signs it out of the
//! store the deployment uses.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE};
use axum::http::request::Parts;
use axum::http::{Extensions, Method};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use crate::auth::session::Sessions;
use crate::mcp::{ToolCall, ToolError, ToolResult};
use crate::oauth_server::{Bearer, ConnectedClient};
use crate::server::RequestId;
use crate::server::origin::ClientOrigin;

/// The most bytes of a dispatched route's answer [`ToolCall::dispatch_json`]
/// reads.
///
/// A tool's answer goes to a model's context, where a few megabytes is already
/// far past useful, so a route answering more than this is a route the tool
/// should not be relaying whole. The bound keeps one such answer from being
/// held in memory without limit.
const MAX_DISPATCHED_ANSWER_BYTES: usize = 8 * 1024 * 1024;

impl ToolCall {
    /// Runs `request` through the application's own routes as the caller.
    ///
    /// The request's own extensions and its `Cookie` and `Authorization`
    /// headers are dropped, so the person the connected client acts for is the
    /// only credential it carries. The route answers exactly as it answers a
    /// browser: a guard's `404`, a validation `400`, a `403` for a permission
    /// the person lacks.
    ///
    /// ```ignore
    /// let response = call
    ///     .dispatch(Request::post(format!("/operator/submissions/{id}/rerun")).body(body)?)
    ///     .await?;
    /// ```
    ///
    /// # Errors
    /// Returns [`ToolError::internal`], logged, when the registry was given no
    /// routes, which is a mistake in the application's composition.
    pub async fn dispatch(&self, request: Request) -> Result<Response, ToolError> {
        let Some(routes) = self.routes.clone() else {
            tracing::error!(
                "an MCP tool dispatched a request, but its registry was given no routes; \
                 hand them over with Registry::routes",
            );
            return Err(ToolError::internal());
        };

        let (mut parts, body) = request.into_parts();
        parts.headers.remove(COOKIE);
        parts.headers.remove(AUTHORIZATION);
        parts.extensions = self.carried.clone();

        // A router's error type is `Infallible`: every failure is a response.
        let Ok(response) = routes.oneshot(Request::from_parts(parts, body)).await;
        Ok(response)
    }

    /// Runs a JSON request through the application's own routes, answering
    /// what the route answered as a tool would.
    ///
    /// `body` is sent as JSON when given. A success answers the route's JSON
    /// (or `null` for an empty body), ready to return or reshape. A refusal
    /// (`4xx`) answers a [`ToolError`] carrying the route's own `message`,
    /// which was written for a person and reads as well to their agent. A
    /// failure of the route's own (`5xx`), already logged where it happened,
    /// answers [`ToolError::internal`].
    ///
    /// ```ignore
    /// let failed = call
    ///     .dispatch_json(Method::GET, "/operator/entries?state=failed", None)
    ///     .await?;
    /// ```
    ///
    /// # Errors
    /// Returns a [`ToolError`] for a refusal or a failure, as above, and
    /// [`ToolError::internal`] for a request that cannot be built or an
    /// answer that is not JSON.
    pub async fn dispatch_json(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> ToolResult {
        let mut builder = Request::builder().method(method).uri(path);
        let body = match body {
            None => Body::empty(),
            Some(value) => {
                builder = builder.header(CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
        };
        let request = builder.body(body).map_err(|error| {
            tracing::error!(
                error.message = %error,
                url.path = path,
                "an MCP tool built a request that is not one: {{error.message}}",
            );
            ToolError::internal()
        })?;

        let response = self.dispatch(request).await?;
        let status = response.status();
        let bytes = http_body_util::Limited::new(response.into_body(), MAX_DISPATCHED_ANSWER_BYTES)
            .collect()
            .await
            .map_err(|error| {
                tracing::error!(
                    error.message = %error,
                    url.path = path,
                    "a dispatched route's answer could not be read: {{error.message}}",
                );
                ToolError::internal()
            })?
            .to_bytes();
        let answer: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|error| {
                tracing::error!(
                    error.message = %error,
                    url.path = path,
                    "a dispatched route answered something that is not JSON: {{error.message}}",
                );
                ToolError::internal()
            })?
        };

        if status.is_success() {
            return Ok(answer);
        }
        if status.is_client_error() {
            let message = answer
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("The request was refused.");
            return Err(ToolError::new(message));
        }
        Err(ToolError::internal())
    }
}

/// What a request dispatched for `caller` carries over from the tool call's
/// own request, whose parts are `parts`.
pub(crate) fn carried(parts: &Parts, caller: &Bearer) -> Extensions {
    let mut carried = Extensions::new();
    carried.insert(ConnectedClient::new(caller.clone()));
    if let Some(id) = parts.extensions.get::<RequestId>() {
        carried.insert(id.clone());
    }
    if let Some(sessions) = parts.extensions.get::<Sessions>() {
        carried.insert(sessions.clone());
    }

    let origin = parts.extensions.get::<ClientOrigin>();
    if let Some(origin) = origin {
        carried.insert(origin.clone());
    }
    // A rate limit charges the address a request came from. The tool call's
    // own was resolved under the trusted proxy rule, and the dispatched request
    // carries no proxy header to resolve it again, so it carries the resolved
    // address as its peer.
    let peer = origin
        .and_then(|origin| origin.address)
        .map(|address| ConnectInfo(SocketAddr::new(address, 0)))
        .or_else(|| parts.extensions.get::<ConnectInfo<SocketAddr>>().copied());
    if let Some(peer) = peer {
        carried.insert(peer);
    }
    carried
}
