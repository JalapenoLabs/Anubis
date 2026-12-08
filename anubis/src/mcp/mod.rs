//! A Model Context Protocol endpoint the application fills with tools.
//!
//! [`router`] serves Streamable HTTP at the path of the resource a
//! [`crate::oauth_server::Server`] handle protects: `/mcp` for the handle
//! [`Server::new`] returns, and any further endpoint an application declared,
//! such as `/mcp/operator`, through [`Server::for_resource`]. Every request
//! must carry a bearer token issued for that endpoint: a request without one
//! is answered `401` with the `WWW-Authenticate` challenge that sends a client
//! to discover the authorization server, sign the person in, and come back,
//! and a token issued for another endpoint is refused the same way. A tool
//! therefore always runs as a person, through [`ToolCall::caller`], and never
//! as an anonymous caller; a session cookie does not authenticate here.
//!
//! The application supplies the tools in a [`Registry`]; the framework ships
//! [`whoami`], which needs no scope and answers who the connection acts for.
//!
//! ```ignore
//! let server = anubis::oauth_server::Server::new(pool.clone(), &config, scopes);
//! let tools = anubis::mcp::Registry::new("Acme", env!("CARGO_PKG_VERSION"))
//!     .tool(anubis::mcp::whoami());
//! let app = Router::new()
//!     .merge(anubis::oauth_server::router(&server, &rate_limit))
//!     .merge(anubis::mcp::router(&server, tools));
//! ```
//!
//! A second endpoint is a second registry, on the handle for its resource:
//!
//! ```ignore
//! .merge(anubis::mcp::router(&server.for_resource("/mcp/operator"), operator_tools))
//! ```
//!
//! # The protocol layer
//!
//! JSON-RPC, both protocol eras, and the transport are `rmcp`'s, the official
//! Rust SDK: the 2025 revisions' `initialize` handshake that shipped clients
//! send, and the stateless 2026-07-28 revision with its `server/discover` and
//! per-request metadata. It runs without sessions and answers plain JSON
//! whenever a tool emits nothing before its result, so any instance can serve
//! any request. Host and Origin are checked against `APP_URL`, which is the
//! DNS-rebinding defense the transport specification requires.
//!
//! # What the framework enforces
//!
//! - **Scopes, as the authorization specification describes.** `tools/list`
//!   answers the tools the connection's scopes allow, which the specification
//!   permits because a token is per-request input. A call to a tool whose
//!   scopes the token lacks is answered `403` with an `insufficient_scope`
//!   challenge naming every scope the tool needs, so a client can ask the
//!   person for them and retry. That means reading the JSON-RPC body before
//!   the protocol layer does, bounded by the transport's own ceiling.
//! - **Arguments**, validated against a tool's input schema before it runs:
//!   `rmcp` advertises a schema without enforcing it.
//! - **Answers**, validated against a tool's output schema before they leave,
//!   because the specification says a server MUST answer what it promised.
//!
//! # Beyond a call and its answer
//!
//! - **Asking the person** mid-call, through multi round-trip requests: a tool
//!   answers [`InputRequests`] of [`Elicitation`]s and reads the answers on the
//!   retry through [`ToolCall::elicited`].
//! - **Tasks**, for work that outlasts a request, offered to a client that
//!   declared the extension; see [`tasks`].
//! - **Resources and skills**, read rather than called; see [`Resource`] and
//!   [`Skill`].

mod answer;
mod dispatch;
mod elicit;
mod reply;
mod resources;
pub mod tasks;
mod tool;

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use http_body_util::{BodyExt, LengthLimitError};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ClientCapabilities,
    ContentBlock, GetSkillRequestParams, GetSkillResult, GetTaskParams, GetTaskResult,
    Implementation, ListResourcesResult, ListSkillsResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    ServerCapabilities, ServerConfig, UpdateTaskParams,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::mcp::elicit::{Answers, Origin, StateRefusal};
use crate::mcp::tool::Abilities;
use crate::oauth_server::{Bearer, Server};
use crate::reporting;

#[doc(inline)]
pub use answer::{Answer, ResourceLink};
#[doc(inline)]
pub use elicit::{Elicitation, ElicitationMode, Elicited, InputRequests};
#[doc(inline)]
pub use reply::Reply;
#[doc(inline)]
pub use resources::{Resource, Skill};
#[doc(inline)]
pub use tool::{Registry, Tool, ToolCall, ToolError, ToolResult};

/// A connection checked out of the application's pool.
type PooledConnection =
    diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>;

/// The largest request body the endpoint reads.
///
/// The transport's own default, stated here so both readers agree: the
/// bearer layer reads a body to find a `tools/call` lacking a scope before
/// the transport parses it again. A tool call's arguments are a model's
/// output, and four mebibytes is far past any a tool should be sent.
const MAX_REQUEST_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Returns the MCP endpoint of the resource `server` protects, to merge at the
/// application's root.
///
/// `/mcp` for the handle [`Server::new`] returns; the handle
/// [`Server::for_resource`] returns serves another declared endpoint, with the
/// tools of its own registry, and accepts only tokens issued for it.
///
/// Every fault in a request to it is filed under
/// [`crate::reporting::Source::Mcp`]; see [`crate::reporting::report_as`].
///
/// # Panics
/// Panics when a tool requires a scope the resource does not offer: no person
/// could ever grant it there, so the tool could never run, and that is a
/// mistake in the application's own composition.
pub fn router(server: &Server, registry: Registry) -> Router {
    for scope in registry.required_scopes() {
        assert!(
            server.scopes().contains(scope),
            "an MCP tool requires the scope {scope:?}, which the resource {} does not offer",
            server.resource_path(),
        );
    }

    let registry = Arc::new(registry);
    let handler = Handler {
        registry: Arc::clone(&registry),
        server: server.clone(),
    };
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        transport_config(server.issuer()),
    );

    let endpoint = Router::new()
        .route_service(server.resource_path(), service)
        .layer(middleware::from_fn_with_state(registry, admit))
        .layer(Extension(server.clone()));
    // Outermost, so every fault in the request is the connected client's: the
    // bearer check's, a tool's, and a route's a tool dispatches, which runs
    // inside the tool's call.
    reporting::report_as(endpoint, reporting::Source::Mcp)
}

/// The transport's settings for a public deployment at `issuer`.
///
/// `rmcp` accepts only loopback `Host` headers unless told otherwise, which is
/// right for a server on a laptop and refuses every request a deployment
/// receives, so the host is `APP_URL`'s. The origin is too, with its port
/// spelled out: a browser page on another origin is exactly what the
/// specification's Origin check exists to refuse, and a program such as
/// Claude Code sends no Origin at all.
fn transport_config(issuer: &str) -> StreamableHttpServerConfig {
    let mut hosts = Vec::new();
    let mut origins = Vec::new();
    if let Ok(url) = Url::parse(issuer)
        && let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default())
    {
        hosts.push(host.to_owned());
        hosts.push(format!("{host}:{port}"));
        origins.push(format!("{}://{host}:{port}", url.scheme()));
    }
    if hosts.is_empty() {
        tracing::error!(
            mcp.issuer = issuer,
            "APP_URL names no host, so the MCP endpoint will refuse every request: {{mcp.issuer}}",
        );
    }

    StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts(hosts)
        .with_allowed_origins(origins)
        .with_max_request_body_bytes(MAX_REQUEST_BODY_BYTES)
}

/// Admits a request before the protocol sees it: a live bearer token for this
/// endpoint, and every scope the tool it calls requires.
///
/// The token is the [`Bearer`] extractor's to check, which answers `401` for
/// a missing, unknown, or foreign one. The scopes need the JSON-RPC message,
/// so the body is read here, within the transport's own ceiling, and handed
/// on unchanged. A message this layer cannot read as a tool call (malformed,
/// another method, a tool nobody registered) passes through to the protocol
/// layer, which answers it in the protocol's own terms; the handler checks
/// the scopes again, so nothing reaches a tool by slipping past this read.
async fn admit(
    State(registry): State<Arc<Registry>>,
    bearer: Bearer,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = match http_body_util::Limited::new(body, MAX_REQUEST_BODY_BYTES)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(error) if error.downcast_ref::<LengthLimitError>().is_some() => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({
                    "message": format!(
                        "An MCP request may be at most {MAX_REQUEST_BODY_BYTES} bytes."
                    ),
                })),
            )
                .into_response();
        }
        Err(error) => {
            tracing::debug!(
                error.message = %error,
                "an MCP request's body could not be read: {{error.message}}",
            );
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "message": "The request body could not be read." })),
            )
                .into_response();
        }
    };

    let called = serde_json::from_slice::<Message>(&bytes)
        .ok()
        .filter(|message| message.method.as_deref() == Some("tools/call"))
        .and_then(|message| message.params)
        .and_then(|params| params.name);
    if let Some(tool) = called.as_deref().and_then(|name| registry.find(name))
        && let Err(challenge) = bearer.require_scopes(tool.scopes.iter().map(String::as_str))
    {
        return challenge.into_response();
    }

    let mut request = Request::from_parts(parts, Body::from(bytes));
    request.extensions_mut().insert(bearer);
    next.run(request).await
}

/// As much of a JSON-RPC message as [`admit`] reads: the method and, for a
/// tool call, the tool's name. Everything else is the protocol layer's.
#[derive(Deserialize)]
struct Message {
    method: Option<String>,
    params: Option<MessageParams>,
}

#[derive(Deserialize)]
struct MessageParams {
    name: Option<String>,
}

/// The caller [`admit`] put on the request the transport handed the handler.
///
/// The bearer layer runs before every request reaches the protocol, so a
/// request without one is a composition bug, logged where it is found.
fn request_parts(context: &RequestContext<RoleServer>) -> Option<(&Parts, Bearer)> {
    let parts = context.extensions.get::<Parts>()?;
    let caller = parts.extensions.get::<Bearer>()?.clone();
    Some((parts, caller))
}

/// The `rmcp` handler: the registry, answering the protocol's requests.
#[derive(Clone)]
struct Handler {
    registry: Arc<Registry>,
    /// The handle the endpoint protects: the pool, and the key a retry's
    /// state is sealed under.
    server: Server,
}

/// What the client declared it can do on the request `context` carries.
///
/// Input requests and tasks are answers of the 2026-07-28 revision, which a
/// client on an earlier one cannot read, so a request on an earlier revision
/// declares neither whatever it says. An `elicitation` capability naming no
/// mode is form mode alone, as the specification reads it for clients that
/// predate URL mode. Tasks count only on an endpoint that `offers_tasks`.
fn abilities(context: &RequestContext<RoleServer>, offers_tasks: bool) -> Abilities {
    let modern = context
        .protocol_version()
        .is_some_and(|version| version.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
    let declared: Option<ClientCapabilities> = context.client_capabilities();
    let (Some(declared), true) = (declared, modern) else {
        return Abilities::default();
    };
    let elicitation = declared.elicitation.as_ref();
    let names_no_mode =
        elicitation.is_some_and(|modes| modes.form.is_none() && modes.url.is_none());
    Abilities {
        form: elicitation.is_some_and(|modes| modes.form.is_some()) || names_no_mode,
        url: elicitation.is_some_and(|modes| modes.url.is_some()),
        // A task needs this endpoint to answer `tasks/get`, which it does only
        // once its registry offered tasks; a client declaring the extension to
        // an endpoint that never did gets results.
        tasks: offers_tasks && declared.supports_tasks(),
    }
}

/// The sentence a retry whose sealed state is refused reads.
fn refused_state(refusal: &StateRefusal) -> ToolError {
    match refusal {
        StateRefusal::Expired => {
            ToolError::new("The answer came too late. Call the tool again from the start.")
        }
        StateRefusal::Unreadable | StateRefusal::Elsewhere => ToolError::new(
            "This retry does not belong to an earlier call of this tool with these arguments. \
             Call the tool again from the start.",
        ),
    }
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        let mut extensions = rmcp::model::ExtensionCapabilities::new();
        if !self.registry.resources.is_empty() || !self.registry.skills.is_empty() {
            capabilities.resources = Some(rmcp::model::ResourcesCapability::default());
        }
        if !self.registry.skills.is_empty() {
            extensions.insert(
                rmcp::model::SKILLS_EXTENSION_ID.to_owned(),
                serde_json::Map::new(),
            );
        }
        if self.registry.tasks {
            extensions.insert(
                rmcp::model::TASKS_EXTENSION_ID.to_owned(),
                serde_json::Map::new(),
            );
        }
        if !extensions.is_empty() {
            capabilities.extensions = Some(extensions);
        }

        let config = ServerConfig::new(capabilities).with_server_info(Implementation::new(
            self.registry.name.clone(),
            self.registry.version.clone(),
        ));
        match &self.registry.instructions {
            Some(instructions) => config.with_instructions(instructions.clone()),
            None => config,
        }
    }

    /// The tools the connection's scopes allow, in registration order.
    ///
    /// The specification lets the list vary by the authorization a request
    /// presents, and a model plans better around tools it can call. A tool
    /// left out is still answered with a step-up challenge if a client calls
    /// it by name. The list goes out with the transport's default `private`
    /// cache scope, which is what a list that differs per caller needs.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let Some((_parts, caller)) = request_parts(&context) else {
            tracing::error!("an MCP tool listing arrived without a bearer caller");
            return Err(ErrorData::internal_error("The caller is unknown.", None));
        };
        let tools = self
            .registry
            .tools
            .iter()
            .filter(|tool| tool.is_granted_to(&caller))
            .map(Tool::definition)
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    /// Lets the transport read a tool's input schema, which it uses to check
    /// the 2026 revision's `Mcp-Param-*` headers against the body.
    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.registry.find(name).map(Tool::definition)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(tool) = self.registry.find(&request.name) else {
            return Err(ErrorData::invalid_params(
                format!("There is no tool named {}.", request.name),
                None,
            ));
        };

        let Some((parts, caller)) = request_parts(&context) else {
            tracing::error!(
                mcp.tool = %request.name,
                "an MCP tool call arrived without a bearer caller: {{mcp.tool}}",
            );
            return Err(ErrorData::internal_error("The caller is unknown.", None));
        };

        // The bearer layer already answered a call lacking a scope with a
        // step-up challenge; this is the backstop for a message it could not
        // read as one, and a tool error rather than a protocol error, so the
        // caller's model reads which scope it needs.
        if let Some(missing) = tool.scopes.iter().find(|scope| !caller.has_scope(scope)) {
            return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                ContentBlock::text(format!(
                    "This connection was not granted the {missing} permission this tool \
                     needs. Reconnect and approve it to use {}.",
                    tool.name,
                )),
            ])));
        }

        // Checked here rather than by the protocol layer, which advertises a
        // schema without enforcing it. A violation is a tool error rather
        // than a protocol error, so the caller's model reads it and can try
        // again with corrected arguments.
        let arguments = request.arguments.unwrap_or_default();
        if let Err(violation) = tool.check_arguments(&arguments) {
            return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                ContentBlock::text(violation),
            ])));
        }

        // A retry brings the person's answers and the state the first call
        // sealed, which it is held to before the tool sees either.
        let origin = Origin {
            grant: caller.grant_id,
            tool: &tool.name,
            arguments: &arguments,
        };
        let answers = match request.request_state.as_deref() {
            None => Answers::default(),
            Some(sealed) => match elicit::read_answers(
                self.server.secret_key(),
                &origin,
                sealed,
                request.input_responses.as_ref(),
            ) {
                Ok(answers) => answers,
                Err(refusal) => {
                    tracing::debug!(
                        mcp.tool = %tool.name,
                        mcp.refusal = ?refusal,
                        "an MCP retry's state was refused: {{mcp.refusal}}",
                    );
                    return Ok(CallToolResponse::Complete(
                        refused_state(&refusal).into_result(),
                    ));
                }
            },
        };

        let abilities = abilities(&context, self.registry.tasks);
        let call = ToolCall {
            carried: dispatch::carried(parts, &caller),
            caller,
            arguments: arguments.clone(),
            pool: self.server.pool().clone(),
            routes: self.registry.routes.clone(),
            tool: tool.name.clone(),
            abilities,
            answers,
        };
        Ok(match (tool.run)(call).await {
            Ok(reply) => self.respond(tool, reply, &origin, abilities),
            Err(error) => CallToolResponse::Complete(error.into_result()),
        })
    }

    /// The resources the endpoint serves. Skill files are read through
    /// `resources/read` but discovered through `skills/list`, so they are not
    /// listed here.
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let resources = self
            .registry
            .resources
            .iter()
            .map(Resource::listing)
            .collect();
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let contents = self
            .registry
            .resources
            .iter()
            .find(|resource| resource.uri() == request.uri)
            .map(Resource::contents)
            .or_else(|| {
                self.registry
                    .skills
                    .iter()
                    .find_map(|skill| skill.read(&request.uri))
            });
        match contents {
            Some(contents) => Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
                vec![contents],
            ))),
            None => Err(ErrorData::invalid_params(
                format!("There is no resource at {}.", request.uri),
                None,
            )),
        }
    }

    async fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        let skills = self.registry.skills.iter().map(Skill::entry).collect();
        Ok(ListSkillsResult::with_all_items(skills))
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        self.registry
            .skills
            .iter()
            .find(|skill| skill.uri() == request.uri)
            .map(|skill| GetSkillResult::new(skill.entry()))
            .ok_or_else(|| {
                ErrorData::invalid_params(format!("There is no skill at {}.", request.uri), None)
            })
    }

    /// A task of this connection's, with its result once it has one.
    async fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        let caller = caller(&context)?;
        let id = task_id(&request.task_id)?;
        let mut connection = self.connection().await?;
        let task = tasks::find(&mut connection, caller.grant_id, id)
            .await
            .map_err(|error| query_failed(&error))?
            .ok_or_else(|| no_such_task(&request.task_id))?;

        let result = task
            .result
            .as_ref()
            .map(|stored| self.held_result(&task.tool, stored));
        Ok(GetTaskResult::new(task.into_detailed(result)))
    }

    /// Records the client's wish to cancel; the job decides when it stops.
    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let caller = caller(&context)?;
        let id = task_id(&request.task_id)?;
        let mut connection = self.connection().await?;
        let exists = tasks::cancel(&mut connection, caller.grant_id, id)
            .await
            .map_err(|error| query_failed(&error))?;
        if !exists {
            return Err(no_such_task(&request.task_id));
        }
        Ok(())
    }

    /// Acknowledges answers to a task's input requests. A task here never
    /// asks for input mid-flight, so there is nothing outstanding to answer,
    /// and the extension says to ignore what nothing asked for.
    async fn update_task(
        &self,
        request: UpdateTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let caller = caller(&context)?;
        let id = task_id(&request.task_id)?;
        let mut connection = self.connection().await?;
        tasks::find(&mut connection, caller.grant_id, id)
            .await
            .map_err(|error| query_failed(&error))?
            .map(|_task| ())
            .ok_or_else(|| no_such_task(&request.task_id))
    }
}

impl Handler {
    /// The protocol's answer to what a tool replied, or the generic refusal
    /// when the reply is one this server must not send: an answer breaking
    /// its output schema, an input request the client cannot show, or a task
    /// for a client that did not declare tasks. Each is a bug in the tool,
    /// logged here.
    fn respond(
        &self,
        tool: &Tool,
        reply: Reply,
        origin: &Origin<'_>,
        abilities: Abilities,
    ) -> CallToolResponse {
        let broken = match reply {
            Reply::Answer(answer) => match tool.check_answer(&answer) {
                Ok(()) => return CallToolResponse::Complete(answer.into_result()),
                Err(broken) => format!("it broke its output schema: {broken}"),
            },
            Reply::InputRequired(requests) => {
                let sealed = requests.into_result(self.server.secret_key(), origin, |mode| {
                    abilities.allows(mode)
                });
                match sealed {
                    Ok(result) => return CallToolResponse::InputRequired(result),
                    Err(failure) => format!("its input request is not one to send: {failure}"),
                }
            }
            Reply::Task(task) if abilities.tasks => {
                return CallToolResponse::Task(task.into_result());
            }
            Reply::Task(_task) => {
                "it answered a task to a client that did not declare tasks".to_owned()
            }
        };
        tracing::error!(
            mcp.tool = %tool.name,
            mcp.violation = %broken,
            "the MCP tool {{mcp.tool}} answered what cannot be sent: {{mcp.violation}}",
        );
        CallToolResponse::Complete(ToolError::internal().into_result())
    }

    async fn connection(&self) -> Result<PooledConnection, ErrorData> {
        self.server.pool().get().await.map_err(|error| {
            tracing::error!(
                error.message = %error,
                "the MCP endpoint could not reach the database: {{error.message}}",
            );
            ErrorData::internal_error(ToolError::internal().message().to_owned(), None)
        })
    }

    /// The result a completed task of `tool` answers, held to the tool's
    /// output schema here, where the registry is, since the job that completed
    /// it had none.
    fn held_result(
        &self,
        tool: &str,
        stored: &serde_json::Value,
    ) -> serde_json::Map<String, serde_json::Value> {
        let checked = match serde_json::from_value::<CallToolResult>(stored.clone()) {
            Err(error) => Err(format!("its stored result does not parse: {error}")),
            Ok(result) if result.is_error == Some(true) => Ok(result),
            Ok(result) => match self.registry.find(tool) {
                None => Ok(result),
                Some(registered) => registered
                    .check_structured(result.structured_content.as_ref())
                    .map(|()| result)
                    .map_err(|broken| format!("it broke its output schema: {broken}")),
            },
        };
        let result = checked.unwrap_or_else(|broken| {
            tracing::error!(
                mcp.tool = tool,
                mcp.violation = %broken,
                "a task of the MCP tool {{mcp.tool}} cannot be answered: {{mcp.violation}}",
            );
            ToolError::internal().into_result()
        });
        match serde_json::to_value(result) {
            Ok(serde_json::Value::Object(object)) => object,
            _ => serde_json::Map::new(),
        }
    }
}

/// The caller the bearer layer put on the request, for a request that is not
/// a tool call.
fn caller(context: &RequestContext<RoleServer>) -> Result<Bearer, ErrorData> {
    request_parts(context)
        .map(|(_parts, caller)| caller)
        .ok_or_else(|| {
            tracing::error!("an MCP request arrived without a bearer caller");
            ErrorData::internal_error("The caller is unknown.", None)
        })
}

/// The task id a request names, which this server always mints as a UUID.
fn task_id(raw: &str) -> Result<uuid::Uuid, ErrorData> {
    raw.parse().map_err(|_error| no_such_task(raw))
}

/// The refusal for a task that does not exist for this connection, which is
/// every task of another connection's too.
fn no_such_task(raw: &str) -> ErrorData {
    ErrorData::invalid_params(format!("There is no task {raw}."), None)
}

fn query_failed(error: &diesel::result::Error) -> ErrorData {
    tracing::error!(
        error.message = %error,
        "an MCP task query failed: {{error.message}}",
    );
    ErrorData::internal_error(ToolError::internal().message().to_owned(), None)
}

/// The framework's own tool: who this connection acts for.
///
/// It requires no scope, because identity is what every token proves, and it
/// is the quickest way for a person to confirm a client connected as the
/// account they meant.
#[must_use]
pub fn whoami() -> Tool {
    Tool::new(
        "whoami",
        "Answer which account this connection acts for, the client it was granted to, and \
         the scopes it holds.",
        |call: ToolCall| async move {
            let user = &call.caller.user;
            Ok(json!({
                "user": {
                    "id": user.id,
                    "email": user.email,
                    "first_name": user.first_name,
                    "last_name": user.last_name,
                },
                "client": call.caller.client_name,
                "scopes": call.caller.scopes,
            }))
        },
    )
}
