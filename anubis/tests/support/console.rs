//! An operator console, owned by these suites: platform routes, and the MCP
//! endpoint whose tools run them.
//!
//! An application's operator endpoint is a second protected resource beside
//! `/mcp`, with scopes of its own, and its tools do what the operator routes
//! already do by running those routes as the caller, so the routes' guards
//! decide and nothing is written twice. This module is that application in
//! miniature: two routes behind [`PlatformMember`], one behind [`SignedIn`]
//! (which a dispatched request must never satisfy), and the registry that
//! reaches them through [`ToolCall::dispatch_json`].

use anubis::audit;
use anubis::auth::SignedIn;
use anubis::db::DbPool;
use anubis::guard::PlatformMember;
use anubis::http::ApiError;
use anubis::mcp::{Registry, Tool, ToolCall, ToolError};
use anubis::oauth_server::{ConnectedClient, Scopes};
use anubis::roles::Action;
use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::header::COOKIE;
use axum::routing::get;
use axum::{Extension, Json, Router};
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Where the operator endpoint is served.
pub const PATH: &str = "/mcp/operator";

/// Reading the console, as the person who connected the client.
pub const SCOPE_READ: &str = "console:read";

/// Writing to the console's ledger.
pub const SCOPE_WRITE: &str = "console:write";

/// What adding a ledger entry records in the audit log.
pub const ENTRY_ADDED: &str = "ledger.entry_added";

/// The operator endpoint's scopes, none of which the public endpoint offers.
pub fn scopes() -> Scopes {
    Scopes::new()
        .scope(SCOPE_READ, "Read the operator console as you")
        .scope(SCOPE_WRITE, "Write to the operator ledger in your name")
}

/// The operator routes, as the application writes them for its browser.
pub fn router() -> Router {
    Router::new()
        .route("/operator/ledger", get(ledger).post(add_entry))
        .route("/operator/signed-in", get(signed_in))
        .route("/operator/broken", get(broken))
}

/// Who the console admitted, and through which connected client if any.
async fn ledger(
    operator: PlatformMember,
    connected: Option<Extension<ConnectedClient>>,
) -> Result<Json<Value>, ApiError> {
    operator.require(Action::Read, "Ledger")?;
    Ok(Json(json!({
        "operator": operator.user.email,
        "client": connected.map(|Extension(connected)| connected.client_name().to_owned()),
    })))
}

#[derive(Deserialize)]
struct EntryBody {
    note: String,
}

/// Records an entry in the audit log, the way any operator act is recorded.
async fn add_entry(
    operator: PlatformMember,
    context: audit::Context,
    Extension(pool): Extension<DbPool>,
    Json(body): Json<EntryBody>,
) -> Result<Json<Value>, ApiError> {
    operator.require(Action::Create, "Ledger")?;
    let mut connection = pool.get().await.map_err(|_error| ApiError::internal())?;
    let recorded: Uuid = audit::record(
        &mut connection,
        &context.by(&operator.user),
        &audit::Event::new(ENTRY_ADDED, "Ledger").label(&body.note),
    )
    .await?;
    Ok(Json(json!({ "recorded": recorded })))
}

/// A route that fails the way an application's does: it logs why at `ERROR`
/// and answers the generic `500`, so an error report has a fault to file from
/// inside a dispatched request.
async fn broken(operator: PlatformMember) -> Result<Json<Value>, ApiError> {
    operator.require(Action::Read, "Ledger")?;
    tracing::error!(
        error.message = "relation \"ledger\" does not exist",
        "the ledger could not be read: {{error.message}}",
    );
    Err(ApiError::internal())
}

/// A route only a browser session reaches, as changing a password is.
async fn signed_in(SignedIn(user): SignedIn) -> Json<Value> {
    Json(json!({ "user": user.email }))
}

/// The operator endpoint's tools, each running an operator route through
/// `routes`.
pub fn tools(routes: Router) -> Registry {
    Registry::new("Anubis test console", "0.0.0")
        .tool(anubis::mcp::whoami())
        .tool(
            Tool::new(
                "read_ledger",
                "Read who the operator console admits.",
                |call: ToolCall| async move {
                    call.dispatch_json(Method::GET, "/operator/ledger", None)
                        .await
                },
            )
            .title("Read the ledger")
            .read_only_hint(true)
            .open_world_hint(false)
            .output_schema(json!({
                "type": "object",
                "properties": {
                    "operator": { "type": "string" },
                    "client": { "type": ["string", "null"] },
                },
                "required": ["operator", "client"],
            }))
            .requires(SCOPE_READ),
        )
        .tool(
            Tool::new(
                "add_ledger_entry",
                "Add a note to the ledger.",
                |call: ToolCall| async move {
                    let body = json!({ "note": call.arguments["note"] });
                    call.dispatch_json(Method::POST, "/operator/ledger", Some(&body))
                        .await
                },
            )
            .destructive_hint(false)
            .input_schema(json!({
                "type": "object",
                "properties": { "note": { "type": "string" } },
                "required": ["note"],
                "additionalProperties": false,
            }))
            .requires(SCOPE_WRITE),
        )
        .tool(
            Tool::new(
                "read_session_route",
                "Run the route only a browser session may.",
                |call: ToolCall| async move {
                    call.dispatch_json(Method::GET, "/operator/signed-in", None)
                        .await
                },
            )
            .requires(SCOPE_READ),
        )
        .tool(
            Tool::new(
                "read_ledger_with_cookie",
                "Read the ledger with a session cookie of somebody else's attached.",
                |call: ToolCall| async move {
                    let cookie = call.arguments["cookie"].as_str().unwrap_or_default();
                    let request = Request::get("/operator/ledger")
                        .header(COOKIE, format!("anubis_session={cookie}"))
                        .body(Body::empty())
                        .map_err(|_error| ToolError::internal())?;
                    let response = call.dispatch(request).await?;
                    let status = response.status().as_u16();
                    let bytes = response
                        .into_body()
                        .collect()
                        .await
                        .map_err(|_error| ToolError::internal())?
                        .to_bytes();
                    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                    Ok(json!({ "status": status, "body": body }))
                },
            )
            .input_schema(json!({
                "type": "object",
                "properties": { "cookie": { "type": "string" } },
                "required": ["cookie"],
            }))
            .requires(SCOPE_READ),
        )
        .tool(read_broken_ledger())
        .tool(Tool::new(
            "probe_abilities",
            "Say what this endpoint lets the calling client do.",
            |call: ToolCall| async move {
                Ok(json!({
                    "tasks": call.supports_tasks(),
                    "form": call.can_elicit(anubis::mcp::ElicitationMode::Form),
                }))
            },
        ))
        .routes(routes)
}

/// The tool that runs the console route that fails, so an error report has a
/// dispatched route's fault to file.
fn read_broken_ledger() -> Tool {
    Tool::new(
        "read_broken_ledger",
        "Run the console route that fails.",
        |call: ToolCall| async move {
            call.dispatch_json(Method::GET, "/operator/broken", None)
                .await
        },
    )
    .requires(SCOPE_READ)
}
