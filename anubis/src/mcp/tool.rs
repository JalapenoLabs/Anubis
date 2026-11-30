//! What an application registers: tools, and the registry that holds them.

use std::collections::BTreeSet;
use std::fmt::{self, Debug, Formatter};
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::http::Extensions;
use diesel_async::AsyncPgConnection;
use rmcp::model::{CallToolResult, ContentBlock, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::db::DbPool;
use crate::mcp::elicit::{Answers, ElicitationMode, Elicited};
use crate::mcp::resources::{Resource, Skill};
use crate::mcp::tasks::{self, StartedTask};
use crate::mcp::{Answer, Reply};
use crate::oauth_server::Bearer;

/// The longest tool name the MCP specification recommends.
const MAX_TOOL_NAME_LENGTH: usize = 128;

/// One call to a tool: who is calling, with what, and the database.
///
/// A tool may also run one of the application's own routes as the caller,
/// through [`ToolCall::dispatch`]; see [`Registry::routes`].
pub struct ToolCall {
    /// The person the connected client acts for, and what they granted it.
    pub caller: Bearer,
    /// The arguments, already checked against the tool's input schema.
    pub arguments: Map<String, Value>,
    /// The application's pool, so a tool reads and writes like a handler.
    pub pool: DbPool,
    /// The routes [`ToolCall::dispatch`] runs, when the registry was given any.
    pub(crate) routes: Option<Router>,
    /// What a dispatched request carries from the call's own request: the
    /// connected client, the request id, where the request came from, and the
    /// session store.
    pub(crate) carried: Extensions,
    /// The tool being called, which a task records.
    pub(crate) tool: String,
    /// What the client declared it can do on this request.
    pub(crate) abilities: Abilities,
    /// The person's answers and the tool's own state, on a retry.
    pub(crate) answers: Answers,
}

/// What a client declared it can do, on one request.
///
/// Read from the request's own `_meta`, because the 2026-07-28 revision has a
/// client declare its capabilities per request rather than once per session,
/// and only on that revision: input requests and tasks are answers a client
/// on an earlier one cannot read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Abilities {
    pub(crate) form: bool,
    pub(crate) url: bool,
    pub(crate) tasks: bool,
}

impl Abilities {
    /// Whether the client can show an elicitation in `mode`.
    pub(crate) fn allows(self, mode: ElicitationMode) -> bool {
        match mode {
            ElicitationMode::Form => self.form,
            ElicitationMode::Url => self.url,
        }
    }
}

impl ToolCall {
    /// Whether the client can show an elicitation in `mode` on this request.
    ///
    /// A tool asks only in a mode the client declared, as the specification
    /// requires, and falls back otherwise: a URL the person opens themselves,
    /// or a status they can ask again for. Asking in an undeclared mode is a
    /// bug the framework logs and answers as [`ToolError::internal`].
    #[must_use]
    pub fn can_elicit(&self, mode: ElicitationMode) -> bool {
        self.abilities.allows(mode)
    }

    /// What the person answered under `key`, when this call is the retry
    /// that brought their answers; see [`crate::mcp::InputRequests`].
    ///
    /// A form's answer is already checked against the schema it was asked
    /// with; an answer that failed it reads as no answer, so the tool asks
    /// again.
    #[must_use]
    pub fn elicited(&self, key: &str) -> Option<&Elicited> {
        self.answers.elicited.get(key)
    }

    /// The value the first call carried to this retry with
    /// [`crate::mcp::InputRequests::state`], verified as the framework sealed
    /// it.
    #[must_use]
    pub fn state(&self) -> Option<&Value> {
        self.answers.state.as_ref()
    }

    /// Whether the client declared the Tasks extension on this request and
    /// this endpoint offers it ([`Registry::offer_tasks`]), so a tool may
    /// answer a task rather than make it wait.
    #[must_use]
    pub fn supports_tasks(&self) -> bool {
        self.abilities.tasks
    }

    /// Starts a task for this call, bound to the connection that made it; see
    /// [`crate::mcp::tasks`].
    ///
    /// # Errors
    /// Returns [`ToolError::internal`], logged, when the client did not
    /// declare the Tasks extension (a tool asks [`ToolCall::supports_tasks`]
    /// first) or the task cannot be stored.
    pub async fn start_task(
        &self,
        connection: &mut AsyncPgConnection,
    ) -> Result<StartedTask, ToolError> {
        if !self.supports_tasks() {
            tracing::error!(
                mcp.tool = %self.tool,
                "the MCP tool {{mcp.tool}} started a task for a client that did not declare tasks",
            );
            return Err(ToolError::internal());
        }
        Ok(tasks::start(connection, self.caller.grant_id, &self.tool).await?)
    }
}

impl Debug for ToolCall {
    /// The pool holds connections that do not implement `Debug`.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolCall")
            .field("caller", &self.caller)
            .field("arguments", &self.arguments)
            .finish_non_exhaustive()
    }
}

/// A tool that ran and could not do what was asked.
///
/// The message reaches the person through their client, so it is written for
/// them; a failure of this server's own is logged where it happened and
/// answered with [`ToolError::internal`], exactly as a handler answers
/// [`crate::http::ApiError::internal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    message: String,
}

impl ToolError {
    /// A failure the caller should read.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// A failure of this server's own, with a deliberately generic message.
    #[must_use]
    pub fn internal() -> Self {
        Self::new("Something went wrong on our side.")
    }

    /// The message the caller reads.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The protocol's error result carrying this message.
    pub(crate) fn into_result(self) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(self.message)])
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ToolError {}

impl From<diesel::result::Error> for ToolError {
    /// Renders a failed query as [`ToolError::internal`], logging the cause.
    fn from(source: diesel::result::Error) -> Self {
        tracing::error!(
            error.message = %source,
            "an MCP tool's query failed: {{error.message}}",
        );
        Self::internal()
    }
}

/// What most tools answer: a JSON value, or a failure the caller reads.
///
/// A tool answering text or links answers an [`Answer`], and one asking for
/// input or starting a task answers a [`Reply`]; [`Tool::new`] takes any of
/// them, since each converts into a [`Reply`].
pub type ToolResult = Result<Value, ToolError>;

type BoxedRun = Arc<
    dyn Fn(ToolCall) -> Pin<Box<dyn Future<Output = Result<Reply, ToolError>> + Send>>
        + Send
        + Sync,
>;

/// A JSON Schema, kept as the object the protocol advertises and compiled
/// once for the checks the framework makes against it.
#[derive(Clone)]
pub(crate) struct Schema {
    pub(crate) object: Map<String, Value>,
    validator: Arc<jsonschema::Validator>,
}

impl Schema {
    /// Compiles `schema`, which must be a JSON object, naming `role` (an
    /// input or an output schema) in the panic when it is not.
    fn compile(schema: Value, role: &str) -> Self {
        let validator = jsonschema::validator_for(&schema)
            .unwrap_or_else(|error| panic!("a tool's {role} schema does not compile: {error}"));
        match schema {
            Value::Object(object) => Self {
                object,
                validator: Arc::new(validator),
            },
            other => panic!("a tool's {role} schema must be a JSON object, got {other}"),
        }
    }

    /// The first way `value` fails the schema, in words a model can act on.
    fn first_violation(&self, value: &Value) -> Option<String> {
        self.validator
            .iter_errors(value)
            .next()
            .map(|violation| format!("at {}: {violation}", violation.instance_path()))
    }
}

/// One tool a connected client may call.
///
/// ```ignore
/// let list_samples = anubis::mcp::Tool::new(
///     "list_samples",
///     "List the published samples.",
///     |call: anubis::mcp::ToolCall| async move {
///         let samples = samples::published(&call.pool).await?;
///         Ok(serde_json::json!({ "samples": samples }))
///     },
/// )
/// .requires("samples:read");
/// ```
///
/// # Hints
///
/// A client decides what to run without asking the person partly from four
/// hints, which default to the specification's cautious reading when a tool
/// leaves them unset: not read-only, destructive, not idempotent, and
/// reaching beyond this deployment. They are hints, and a client trusts them
/// only as far as it trusts this server, so they never stand in for the
/// tool's own authorization.
///
/// ```ignore
/// let list_samples = anubis::mcp::Tool::new("list_samples", "List the samples.", run)
///     .title("List samples")
///     .read_only_hint(true)
///     .open_world_hint(false)
///     .output_schema(json!({
///         "type": "object",
///         "properties": { "samples": { "type": "array" } },
///         "required": ["samples"],
///     }));
/// ```
#[derive(Clone)]
pub struct Tool {
    pub(crate) name: String,
    pub(crate) description: String,
    title: Option<String>,
    input: Schema,
    output: Option<Schema>,
    annotations: ToolAnnotations,
    pub(crate) scopes: Vec<String>,
    pub(crate) run: BoxedRun,
}

impl Debug for Tool {
    /// The handler is a closure, so it is left out.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.name)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}

impl Tool {
    /// A tool taking no arguments and requiring no scope beyond a connection.
    ///
    /// # Panics
    /// Panics when `name` is empty, longer than 128 characters, or holds a
    /// character outside `[A-Za-z0-9_.-]`, which the MCP specification
    /// recommends and clients rely on. A bad name is a mistake in the
    /// application's own source, caught the first time it boots.
    #[must_use]
    pub fn new<Run, Running, Output>(
        name: impl Into<String>,
        description: impl Into<String>,
        run: Run,
    ) -> Self
    where
        Run: Fn(ToolCall) -> Running + Send + Sync + 'static,
        Running: Future<Output = Result<Output, ToolError>> + Send + 'static,
        Output: Into<Reply> + 'static,
    {
        let name = name.into();
        assert!(
            !name.is_empty()
                && name.len() <= MAX_TOOL_NAME_LENGTH
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')),
            "tool name {name:?} must be 1 to 128 characters of [A-Za-z0-9_.-]",
        );

        // What the specification recommends for a tool without parameters.
        let no_arguments = json!({ "type": "object", "additionalProperties": false });
        Self {
            name,
            description: description.into(),
            title: None,
            input: Schema::compile(no_arguments, "input"),
            output: None,
            annotations: ToolAnnotations::new(),
            scopes: Vec::new(),
            run: Arc::new(move |call| {
                let running = run(call);
                Box::pin(async move { running.await.map(Into::into) })
            }),
        }
    }

    /// Sets the JSON Schema the arguments must satisfy.
    ///
    /// The framework checks every call against it before the tool runs (the
    /// protocol layer only advertises it), so a tool reads
    /// [`ToolCall::arguments`] knowing their shape.
    ///
    /// # Panics
    /// Panics when `schema` is not a JSON object, which the specification
    /// requires of an input schema, or is not a schema at all.
    #[must_use]
    pub fn input_schema(mut self, schema: Value) -> Self {
        self.input = Schema::compile(schema, "input");
        self
    }

    /// Sets the JSON Schema the tool's structured content conforms to.
    ///
    /// Advertised as the tool's `outputSchema`, so an agent can rely on the
    /// shape of the answer. The framework holds the tool to it: an answer
    /// with no structured content, or with content the schema refuses, is a
    /// bug in the tool, logged with the violation and answered to the caller
    /// as [`ToolError::internal`], because the specification says a server
    /// MUST answer what its schema promises.
    ///
    /// # Panics
    /// Panics when `schema` is not a JSON object, or is not a schema at all.
    #[must_use]
    pub fn output_schema(mut self, schema: Value) -> Self {
        self.output = Some(Schema::compile(schema, "output"));
        self
    }

    /// Sets the name a person reads for the tool, beside its program name.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Hints whether the tool leaves everything as it found it.
    #[must_use]
    pub fn read_only_hint(mut self, read_only: bool) -> Self {
        self.annotations = self.annotations.read_only(read_only);
        self
    }

    /// Hints whether the tool may destroy or overwrite, rather than only add.
    ///
    /// Meaningful only for a tool that is not read-only.
    #[must_use]
    pub fn destructive_hint(mut self, destructive: bool) -> Self {
        self.annotations = self.annotations.destructive(destructive);
        self
    }

    /// Hints whether calling the tool again with the same arguments changes
    /// nothing more.
    #[must_use]
    pub fn idempotent_hint(mut self, idempotent: bool) -> Self {
        self.annotations = self.annotations.idempotent(idempotent);
        self
    }

    /// Hints whether the tool reaches beyond this deployment, to the web or
    /// another service, rather than only into its own records.
    #[must_use]
    pub fn open_world_hint(mut self, open_world: bool) -> Self {
        self.annotations = self.annotations.open_world(open_world);
        self
    }

    /// Checks `arguments` against the input schema, answering the first
    /// violation in words the caller's model can correct itself from.
    pub(crate) fn check_arguments(&self, arguments: &Map<String, Value>) -> Result<(), String> {
        let arguments = Value::Object(arguments.clone());
        match self.input.first_violation(&arguments) {
            None => Ok(()),
            Some(violation) => Err(format!(
                "The arguments do not match the tool's input schema {violation}"
            )),
        }
    }

    /// Checks an answer against the output schema, when the tool declared one,
    /// answering what is wrong with it for the log.
    pub(crate) fn check_answer(&self, answer: &Answer) -> Result<(), String> {
        self.check_structured(answer.structured_content())
    }

    /// Checks structured content against the output schema, when the tool
    /// declared one: what the tool answered now, or what a task it started
    /// stored.
    pub(crate) fn check_structured(&self, structured: Option<&Value>) -> Result<(), String> {
        let Some(output) = &self.output else {
            return Ok(());
        };
        let Some(structured) = structured else {
            return Err("it declares an output schema and answered no structured content".into());
        };
        match output.first_violation(structured) {
            None => Ok(()),
            Some(violation) => Err(format!(
                "its structured content fails its output schema {violation}"
            )),
        }
    }

    /// Whether `caller` holds every scope this tool requires.
    pub(crate) fn is_granted_to(&self, caller: &Bearer) -> bool {
        self.scopes.iter().all(|scope| caller.has_scope(scope))
    }

    /// The protocol's description of this tool.
    pub(crate) fn definition(&self) -> rmcp::model::Tool {
        let mut definition = rmcp::model::Tool::new(
            self.name.clone(),
            self.description.clone(),
            Arc::new(self.input.object.clone()),
        );
        if let Some(title) = &self.title {
            definition = definition.with_title(title.clone());
        }
        if let Some(output) = &self.output {
            definition = definition.with_raw_output_schema(Arc::new(output.object.clone()));
        }
        if self.annotations != ToolAnnotations::new() {
            definition = definition.with_annotations(self.annotations.clone());
        }
        definition
    }

    /// Requires `scope` of the connection calling this tool.
    ///
    /// A call from a connection without it is answered with an error naming
    /// the scope, and the tool never runs.
    #[must_use]
    pub fn requires(mut self, scope: impl Into<String>) -> Self {
        self.scopes.push(scope.into());
        self
    }
}

/// The application's tools, and how the endpoint introduces itself.
///
/// ```ignore
/// let registry = anubis::mcp::Registry::new("Acme", env!("CARGO_PKG_VERSION"))
///     .tool(anubis::mcp::whoami())
///     .tool(list_samples);
/// ```
#[derive(Debug, Clone)]
pub struct Registry {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) instructions: Option<String>,
    pub(crate) tools: Vec<Tool>,
    pub(crate) routes: Option<Router>,
    pub(crate) resources: Vec<Resource>,
    pub(crate) skills: Vec<Skill>,
    pub(crate) tasks: bool,
}

impl Registry {
    /// An empty registry for the server named `name` at `version`.
    #[must_use]
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            instructions: None,
            tools: Vec::new(),
            routes: None,
            resources: Vec::new(),
            skills: Vec::new(),
            tasks: false,
        }
    }

    /// Sets what a client's model is told about this server as a whole.
    #[must_use]
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Adds a tool.
    ///
    /// # Panics
    /// Panics when a tool of the same name is already registered.
    #[must_use]
    pub fn tool(mut self, tool: Tool) -> Self {
        assert!(
            self.find(&tool.name).is_none(),
            "MCP tool {:?} is registered twice",
            tool.name,
        );
        self.tools.push(tool);
        self
    }

    /// Hands the tools the application's own routes, to run as their caller.
    ///
    /// [`ToolCall::dispatch`] sends a request through `routes` as the person
    /// the connected client acts for, so a tool can do what an existing
    /// route does under that route's own guards, rather than with a second
    /// copy of its rules. Pass exactly the routes the tools should reach, with
    /// the layers they need (`anubis::guard::layer` above all): an operator
    /// endpoint hands over the operator routes, and nothing hands over the
    /// account or OAuth routes, which would let a tool approve a client or
    /// change what the person signs in with.
    #[must_use]
    pub fn routes(mut self, routes: Router) -> Self {
        self.routes = Some(routes);
        self
    }

    /// Serves `resource`, which a client lists with `resources/list` and
    /// reads with `resources/read`.
    ///
    /// # Panics
    /// Panics when a resource at the same URI is already registered, or the
    /// URI is a `skill://` one, which [`Registry::skill`] serves.
    #[must_use]
    pub fn resource(mut self, resource: Resource) -> Self {
        assert!(
            !resource.uri().starts_with("skill://"),
            "the resource {:?} is under skill://, which only skills are served from",
            resource.uri(),
        );
        assert!(
            self.resources
                .iter()
                .all(|registered| registered.uri() != resource.uri()),
            "the MCP resource {:?} is registered twice",
            resource.uri(),
        );
        self.resources.push(resource);
        self
    }

    /// Serves `skill` through the Skills extension; see [`Skill`].
    ///
    /// # Panics
    /// Panics when a skill of the same name is already registered, or the
    /// skill breaks a rule the extension sets, such as its size.
    #[must_use]
    pub fn skill(mut self, skill: Skill) -> Self {
        if let Err(broken) = skill.check() {
            panic!("the skill {:?} {broken}", skill.name());
        }
        assert!(
            self.skills
                .iter()
                .all(|registered| registered.name() != skill.name()),
            "the skill {:?} is registered twice",
            skill.name(),
        );
        self.skills.push(skill);
        self
    }

    /// Offers the Tasks extension, so a tool may answer a task to a client
    /// that declared it; see [`crate::mcp::tasks`].
    ///
    /// Off until asked for, because a task needs the application to run the
    /// work somewhere a request is not, on its job queue.
    #[must_use]
    pub fn offer_tasks(mut self) -> Self {
        self.tasks = true;
        self
    }

    pub(crate) fn find(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    /// Every scope some tool requires, for checking against what the
    /// authorization server declared.
    pub(crate) fn required_scopes(&self) -> BTreeSet<&str> {
        self.tools
            .iter()
            .flat_map(|tool| tool.scopes.iter().map(String::as_str))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Registry, Tool};
    use crate::mcp::Answer;

    fn noop(name: &str) -> Tool {
        Tool::new(name, "Does nothing.", |_call| async { Ok(json!({})) })
    }

    #[test]
    fn a_tool_starts_with_an_argumentless_schema() {
        let tool = noop("noop");

        assert_eq!(tool.input.object["type"], "object");
        assert_eq!(tool.input.object["additionalProperties"], false);
    }

    #[test]
    fn a_definition_carries_the_title_the_hints_and_the_output_schema() {
        let bare = serde_json::to_value(noop("bare").definition()).expect("a tool serializes");
        assert!(bare.get("annotations").is_none(), "{bare}");
        assert!(bare.get("outputSchema").is_none(), "{bare}");

        let described = noop("list_samples")
            .title("List samples")
            .read_only_hint(true)
            .destructive_hint(false)
            .idempotent_hint(true)
            .open_world_hint(false)
            .output_schema(json!({ "type": "array", "items": { "type": "string" } }));
        let rendered = serde_json::to_value(described.definition()).expect("a tool serializes");

        assert_eq!(rendered["title"], "List samples");
        assert_eq!(
            rendered["annotations"],
            json!({
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            }),
        );
        assert_eq!(rendered["outputSchema"]["type"], "array");
    }

    #[test]
    fn a_reply_is_held_to_the_output_schema() {
        let tool = noop("count").output_schema(json!({
            "type": "object",
            "properties": { "count": { "type": "integer" } },
            "required": ["count"],
        }));

        assert_eq!(
            tool.check_answer(&Answer::structured(json!({ "count": 3 }))),
            Ok(())
        );
        let wrong = tool
            .check_answer(&Answer::structured(json!({ "count": "three" })))
            .expect_err("a string is not an integer");
        assert!(wrong.contains("/count"), "{wrong}");
        assert!(
            tool.check_answer(&Answer::text("three")).is_err(),
            "a schema promises structured content",
        );
        assert_eq!(
            noop("free").check_answer(&Answer::text("anything")),
            Ok(()),
            "a tool without a schema answers what it likes",
        );
    }

    #[test]
    #[should_panic(expected = "output schema must be a JSON object")]
    fn an_output_schema_must_be_an_object() {
        let _tool = noop("noop").output_schema(json!(true));
    }

    #[test]
    fn a_registry_knows_which_scopes_its_tools_need() {
        let registry = Registry::new("Test", "1.0.0")
            .tool(noop("read").requires("samples:read"))
            .tool(
                noop("write")
                    .requires("entries:write")
                    .requires("samples:read"),
            );

        let required: Vec<&str> = registry.required_scopes().into_iter().collect();
        assert_eq!(required, ["entries:write", "samples:read"]);
    }

    #[test]
    #[should_panic(expected = "registered twice")]
    fn a_tool_name_is_registered_once() {
        let _registry = Registry::new("Test", "1.0.0")
            .tool(noop("same"))
            .tool(noop("same"));
    }

    #[test]
    #[should_panic(expected = "[A-Za-z0-9_.-]")]
    fn a_tool_name_with_a_space_is_a_bug() {
        let _tool = noop("list samples");
    }

    #[test]
    #[should_panic(expected = "must be a JSON object")]
    fn an_input_schema_must_be_an_object() {
        let _tool = noop("noop").input_schema(json!(true));
    }

    #[test]
    fn arguments_are_held_to_the_schema() {
        let tool = noop("note").input_schema(json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"],
        }));
        let arguments = |value: serde_json::Value| match value {
            serde_json::Value::Object(object) => object,
            _ => unreachable!("the test passes objects"),
        };

        assert_eq!(
            tool.check_arguments(&arguments(json!({ "text": "hi" }))),
            Ok(())
        );
        let refused = tool
            .check_arguments(&arguments(json!({ "text": 42 })))
            .expect_err("a number is not a string");
        assert!(refused.contains("/text"), "{refused}");
        assert!(
            noop("bare")
                .check_arguments(&arguments(json!({ "extra": 1 })))
                .is_err()
        );
    }
}
