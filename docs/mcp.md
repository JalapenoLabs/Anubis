# The MCP endpoint

`anubis::mcp` serves a [Model Context Protocol](https://modelcontextprotocol.io) endpoint at `/mcp`, and the application fills it with tools; an application with a second audience, such as its operators, serves a second endpoint beside it with tools and scopes of its own ([endpoints and resources](#endpoints-and-resources)). A person adds the deployment to their agent once:

```sh
claude mcp add --transport http acme https://acme.example.com/mcp
```

In Codex the same URL is added as a remote MCP server, and `codex mcp login acme` starts the sign-in.

The first call answers `401`, the agent discovers the [authorization server](oauth-server.md), the person signs in and approves it in the browser, and from then on every tool call runs as that person, under the scopes they granted.

## Tools

A tool is a name, a description, an optional JSON Schema for its arguments, the scopes it requires, and an async function:

```rust
let list_projects = anubis::mcp::Tool::new(
    "list_projects",
    "List the projects you can see.",
    |call: anubis::mcp::ToolCall| async move {
        let projects = projects::visible_to(&call.pool, call.caller.user.id).await?;
        Ok(serde_json::json!({ "projects": projects }))
    },
)
.input_schema(serde_json::json!({
    "type": "object",
    "properties": { "search": { "type": "string" } },
    "additionalProperties": false,
}))
.requires("projects:read");

let tools = anubis::mcp::Registry::new("Acme", env!("CARGO_PKG_VERSION"))
    .tool(anubis::mcp::whoami())
    .tool(list_projects);
```

`ToolCall` carries `caller` (an `oauth_server::Bearer`: the `User`, the scopes, the client), the `arguments`, and the `pool`. A tool answers a JSON value, which is returned as `structuredContent` and as a text block, or a `ToolError`, whose message the person's agent reads. `ToolError::internal()` and `From<diesel::result::Error>` log the cause and answer a generic sentence, the same discipline `ApiError::internal` follows.

### Describing a tool

Beyond its name, description, and schema, a tool says what kind of tool it is, and what it answers:

```rust
let list_projects = anubis::mcp::Tool::new("list_projects", "List the projects you can see.", run)
    .title("List projects")
    .read_only_hint(true)
    .open_world_hint(false)
    .output_schema(serde_json::json!({
        "type": "object",
        "properties": { "projects": { "type": "array" } },
        "required": ["projects"],
    }))
    .requires("projects:read");
```

- **Four hints**, the specification's `annotations`: `read_only_hint`, `destructive_hint` (meaningful only when not read-only), `idempotent_hint`, and `open_world_hint` (whether the tool reaches beyond this deployment). A client decides what to run without asking the person partly from them; unset, each reads as the specification's cautious default. They are hints a client trusts only as far as it trusts this server, never a substitute for the tool's own authorization.
- **`title`**, the name a person reads beside the program's.
- **`output_schema`**, advertised as `outputSchema`, which is what lets an agent rely on an answer's shape. The framework holds the tool to it: an answer the schema refuses, or no structured content at all, is a bug in the tool, logged with the violation and answered as the generic `ToolError::internal()` sentence, because the specification says a server MUST answer what its schema promises. Any schema works, an array included; a client on a 2025 revision, which reads structured content as an object, is sent the answer as text instead.

### Answering with links

A tool that hands back something too large or too private for the result, a download above all, answers a link the client fetches itself rather than the bytes:

```rust
Ok(anubis::mcp::Answer::structured(json!({ "sample": sample.slug })).link(
    anubis::mcp::ResourceLink::new(signed_url, format!("{}.zip", sample.slug))
        .mime_type("application/zip")
        .description("The sample's bundle. The link lasts five minutes."),
))
```

`Answer` is what a tool answers when it succeeds; a JSON value is one already, which is why `Ok(json!(...))` needs nothing more. A tool that asks the person for input or starts a task answers a `Reply` instead ([below](#asking-the-person-mid-call)), and every one of these converts into it. `Answer::text` answers text with no structured content. Each `ResourceLink` is a `resource_link` content block after the structured content's text.

**A tool is the person, never more.** It runs behind no guard of its own, so it calls the same functions the application's handlers call, with the same authorization: an ownership check that answers `404` to a handler answers a tool error to an agent. Wrap the existing checks rather than writing new ones.

The starter declares its tools in `mcp_tools` in `lib.rs`. The framework ships one, `whoami`, which needs no scope and answers the account, the client, and the scopes the connection holds: the quickest way for a person to confirm they connected as who they meant.

### What is checked before a tool runs

1. **A bearer token** for this endpoint. Every request needs one; see below.
2. **The scopes.** `tools/list` answers only the tools the connection's scopes allow, which the specification permits because a token is per-request input, and which keeps an agent from planning around tools it cannot call. A call to a tool whose scopes the token lacks, listed or not, is answered `403` with a step-up challenge naming every scope the tool needs at once: `WWW-Authenticate: Bearer resource_metadata="...", error="insufficient_scope", scope="..."`. A client that supports step-up asks the person for them and retries; one that does not reports the refusal. Deciding that means reading the JSON-RPC body before the protocol layer does, which the bearer layer does within the transport's own 4 MiB ceiling, handing the body on unchanged. The handler checks the scopes again, as a tool error naming the scope, for a message the layer could not read as a tool call. Booting with a tool that requires a scope its endpoint does not offer panics, because nobody could ever grant it there.
3. **The arguments.** They are validated against the tool's input schema with the `jsonschema` crate. A violation is a tool error rather than a protocol error, so the agent's model reads which argument was wrong and can try again. `rmcp` advertises schemas without enforcing them, which is why the framework does.

A filtered list goes out with the transport's `private` cache scope, which is what a list that differs per caller needs.

## Running the application's own routes

An operator tool that triggers what an operator route already does should run that route, under its own guards, validation, and audit, rather than a second copy of its rules. A registry is handed the routes its tools may run, and a tool runs one as its caller:

```rust
let operator_tools = anubis::mcp::Registry::new("Acme console", env!("CARGO_PKG_VERSION"))
    .tool(rerun_entry)
    .routes(operator_routes.clone());

// Inside the tool:
call.dispatch_json(Method::POST, &format!("/operator/entries/{id}/rerun"), Some(&body)).await
```

`ToolCall::dispatch` sends a request through those routes in process; `dispatch_json` is the same for a JSON route, answering the route's JSON on success, a `ToolError` carrying the route's own `message` on a `4xx`, and the generic sentence on a `5xx`, which the route already logged. The request carries an `oauth_server::ConnectedClient` naming the person the connected client acts for, and `CurrentUser` admits it in place of a session, so `guard::PlatformMember`, the tenant guards, and every role check decide exactly as they do for that person's browser. A route that wants to know a request came through a connected client, or to hold it to a scope, takes `Option<Extension<ConnectedClient>>`.

**Nothing outside the process can put one on a request.** It is a request extension, which a request arriving over the network never carries; nothing reads a header, cookie, or query string to make one; it has no public constructor; and the only code that creates one is the dispatch, from the bearer the endpoint already authenticated. The dispatched request is built fresh: the tool's own `Cookie` and `Authorization` headers and extensions are dropped, so the person is the only credential it carries. `mcp_flow.rs` sends every plausible forgery to an operator route over a real socket, through `server::harden`, and each is refused.

What it carries over from the tool call's own request is what a route reads: the request id, so the route's logs and audit events tie back to the MCP request; where the request came from, so an audit row names the client's address and a rate limit charges it; and the session store, so an operator route that signs an account out does so in the store the deployment uses. **Every audit event a dispatched route records names the client**, in `connected_client`, beside the person; see [audit.md](audit.md#what-a-row-says).

**What a tool reaches is what the application hands over.** Pass exactly the routes the tools should run, with the layers they need (`anubis::guard::layer` above all). `SignedIn` never admits a connected client, so a tool can never change the person's password, and no application should hand over the account or OAuth routes, which would let a tool approve a client or change how the person signs in.

Names are 1 to 128 characters of `[A-Za-z0-9_.-]`, input schemas must be JSON objects that compile, and a name registers once; each is checked at boot, with a panic naming the mistake.

## Asking the person mid-call

A tool that needs something from the person before it can finish answers `InputRequests` instead of a result. The client asks the person, then calls the tool again with the same arguments and their answers. This is the 2026-07-28 revision's multi round-trip request pattern (SEP-2322), and it needs no state on the server between the two calls:

```rust
use anubis::mcp::{Elicitation, ElicitationMode, Elicited, InputRequests, Reply, ToolError};

let rerun = Tool::new("rerun_entry", "Re-run an entry's rating.", |call: ToolCall| async move {
    match call.elicited("confirm") {
        Some(Elicited::Accepted(_)) => {}
        Some(_) => return Ok(Reply::from(json!({ "rerun": false }))),
        None if !call.can_elicit(ElicitationMode::Form) => {
            return Err(ToolError::new("Confirm the re-run on the console instead."));
        }
        None => {
            let confirm = Elicitation::form(
                "Re-run this entry?",
                json!({ "type": "object", "properties": {} }),
            );
            return Ok(InputRequests::new()
                .elicit("confirm", confirm)
                .state(json!({ "entry": entry_id }))
                .into());
        }
    }
    // The person confirmed; `call.state()` is what the first call carried.
    ...
});
```

- **Two modes.** `Elicitation::form` asks for a flat JSON Schema of strings, numbers, integers, booleans, and enums, and the answer comes back through the client. `Elicitation::url` sends the person to a page of this application in their browser, and nothing they type there passes through the client. The specification requires URL mode for passwords, API keys, access tokens, and payment details. The page identifies the person by their own session and checks they are the one the tool was called for, because a URL can be passed on. A client accepting a URL elicitation only says the person agreed to open the page, so the tool learns the outcome from its own records on the next call.
- **A tool asks only in a mode the client declared.** `ToolCall::can_elicit(mode)` reads the request's own declared capabilities. An `elicitation` capability that names no mode means form mode alone, and a client on a 2025 revision declares neither, because it cannot read an input request. A tool falls back when the mode it wants is missing: a URL the person opens themselves, or a status to ask for again. Asking in an undeclared mode, asking nothing, or a form schema a client cannot draw is a bug in the tool. It is logged and answered as the generic internal sentence.
- **The retry is held to the first call.** What the retry needs travels in `requestState`, which the client must echo but could tamper with. The framework seals it with `ANUBIS_SECRET_KEY` (AES-256-GCM, `auth::secret_box`) around everything the specification asks a server to bind: the grant the first call came from, the tool, a digest of its arguments (key order does not matter), what was asked and in which mode, a 15-minute expiry, and the tool's own `state`. A retry whose state fails any of these is answered with a tool error asking the client to call the tool again from the start. A form answer that fails the schema it was asked with reads as unanswered, so the tool asks again. An answer to something never asked is ignored.
- **The seal is not single use.** A retry can be replayed within its 15 minutes by the same connection with the same arguments. A tool whose confirmed action must happen once, such as a payment, keeps that fact in its own records, as the specification says.

## Tasks

A tool whose work outlasts a request answers a task instead of a result, for a client that declared the `io.modelcontextprotocol/tasks` extension on that request. The client polls `tasks/get` until the task finishes, from any instance and after any reconnect:

```rust
let rate = Tool::new("rate_entry", "Rate an entry.", |call: ToolCall| async move {
    let mut connection = call.pool.get().await.map_err(|_error| ToolError::internal())?;
    if !call.supports_tasks() {
        // Every tool keeps a fallback: a status the agent can ask for again.
        return Ok(Reply::from(json!({ "status": "queued", "check_with": "entry_status" })));
    }
    let task = call.start_task(&mut connection).await?;
    jobs::enqueue(&mut connection, &RateEntry { task: task.id() }).await?;
    Ok(task.into())
});

// In the job, as the work goes:
anubis::mcp::tasks::report(&mut connection, task, "Rated 3 of 6 dimensions").await?;
if anubis::mcp::tasks::is_cancelled(&mut connection, task).await? { return Ok(()); }
anubis::mcp::tasks::complete(&mut connection, task, Ok(json!({ "score": 82 }))).await?;
```

- **Offered when asked for.** `Registry::offer_tasks()` declares the extension in `server/discover`, since a task needs the application to run the work somewhere a request is not. `rmcp` answers `-32021` to a `tasks/*` request from a client that did not declare it, and `ToolCall::start_task` refuses to start one for such a client.
- **A task is a row**, `mcp_tasks`, bound to the grant whose token started it, which is the authorization context the extension asks for. Another connection reads it as a task that does not exist, and revoking the connection ends access with it. It lives a day (`ttlMs`), finished or not, and expired tasks are swept as new ones start. Clients are told to poll every five seconds.
- **The application does the work and reports it.** `tasks::report` sets the status message, cut to 280 characters. `tasks::complete` finishes the task with what the tool would have answered: an answer, or a `ToolError` the agent reads. `tasks::fail` ends it in a failure of this server's own, answered with the generic error. `tasks::is_cancelled` says whether the client asked to stop, since cancellation is cooperative. A task that already finished keeps its outcome, so a job that runs twice cannot replace an answer a client may have read.
- **A completed result is held to the tool's output schema** when `tasks/get` reads it, because the registry is there and not in the job that completed it.
- **No input mid-task yet.** A task here never moves to `input_required`, so `tasks/update` acknowledges and ignores the answers, as the extension says to for anything nobody asked for.

## Resources and skills

An endpoint also serves what an agent reads rather than calls. Both are declared in Rust and compiled into the application, like tools:

```rust
let registry = anubis::mcp::Registry::new("Acme", env!("CARGO_PKG_VERSION"))
    .skill(
        anubis::mcp::Skill::new("acme", include_str!("../skills/acme/SKILL.md"))
            .file("references/scoring.md", SCORING_REFERENCE),
    )
    .resource(
        anubis::mcp::Resource::text("acme://rubric", "rubric", RUBRIC).mime_type("text/markdown"),
    );
```

- **Resources** are listed by `resources/list` and read by `resources/read`, as text or base64 bytes. The `resources` capability is declared once a registry holds one.
- **Skills** are the Skills extension (SEP-2640). `skills/list` and `skills/get` answer each skill's frontmatter and its manifest, and every file is read through `resources/read` at `skill://<name>/<path>`. The manifest is computed from the very bytes served, with a SHA-256 digest and a size per file, which a host verifies before loading anything. `Registry::skill` checks the rest when the application boots: `SKILL.md` opens with YAML frontmatter whose `name` is the skill's and which carries a `description`; the name is one the Agent Skills specification allows; every path stays inside the skill; and the whole stays within the extension's 512 files and 16 MiB. Text holding a NUL is sent as bytes, so the host verifies the same bytes either way. Skill files are not listed by `resources/list`; a client finds them through `skills/list`.
- **A client without the Skills extension** still reads the server's `instructions` (`Registry::instructions`), so a skill adds to them rather than replaces them.
- An unknown URI is `-32602`, as the specification asks.

## Authentication

Every endpoint is bearer-only. A request without a token, or with one that is unknown, expired, revoked, or bound to another resource (another endpoint of the same deployment included), answers `401` with that endpoint's own metadata and scopes:

```
WWW-Authenticate: Bearer resource_metadata="<APP_URL>/.well-known/oauth-protected-resource/mcp", scope="<declared scopes>"
```

and `error="invalid_token"` added when a token was presented. A valid token for an account on an operator's temporary password answers `403` with the code `password_change_required` instead, as every session route does; see [tenancy.md](tenancy.md#temporary-passwords). A session cookie never authenticates here: the browser's credential and the program's are different things, and a page on this origin making MCP calls with the person's cookie is exactly what the endpoint must not allow.

## Protocol and transport

The protocol layer is [`rmcp`](https://crates.io/crates/rmcp), the official Rust SDK, pinned exactly at 3.12.0 with only its `server` and `transport-streamable-http-server` features. It ships a minor release most weeks, and the framework answers the protocol on its behalf, so a newer one is taken deliberately, never by a lockfile resolving it. It serves both protocol eras on one endpoint:

- **The 2025 revisions**, which shipped clients send today: the `initialize` handshake and `notifications/initialized`, then requests.
- **The 2026-07-28 revision**: no handshake, `server/discover`, per-request `_meta`, and the `MCP-Protocol-Version`, `Mcp-Method`, and `Mcp-Name` headers, which `rmcp` validates.

It runs **without sessions** and answers plain JSON whenever a tool emits nothing before its result, so any instance behind a load balancer can serve any request and nothing is held in memory between them. `GET /mcp`, the server-to-client stream the 2026 revision removed, answers `405`.

The transport checks `Host` and `Origin` against `APP_URL`, which is the DNS-rebinding defense the specification requires: a request naming another host is refused, and a request from a browser page on another origin answers `403`. Programs such as Claude Code send no `Origin` and pass. `rmcp` accepts only loopback hosts unless told otherwise, so this is configured from `APP_URL` rather than left at its default.

## Endpoints and resources

Each endpoint is the protected resource it is served at, and its path is declared once, in Rust, with its scopes ([oauth-server.md](oauth-server.md#more-than-one-endpoint)): the Protected Resource Metadata's path, the challenge's URL, the `resource` the authorization server binds, and the mount all derive from it, so no two places have to agree on a setting. `/mcp` is the default, and a second endpoint is a second registry on the handle for its resource:

```rust
let tools = anubis::mcp::router(&authorization, entrant_tools);
let console = anubis::mcp::router(&authorization.for_resource("/mcp/operator"), operator_tools);
```

Every endpoint lives at `/mcp` or beneath it, so it is under the reserved prefix and the development proxy. In development, `APP_URL` is the Vite server, and the starter's `vite.config.ts` proxies `/mcp`, `/oauth`, and `/.well-known` to the backend, so `claude mcp add --transport http dev http://localhost:5173/mcp` connects to a local stack.

## When something fails

A fault in a request to any MCP endpoint is filed under its own [source](reporting.md#sources), `mcp`, rather than the server's: the router marks the request outermost, so the bearer check, every tool, and every route a tool dispatches are covered, including a tool's work on the tasks the protocol layer spawns inside the request. The report names the account the token acts for, which the bearer check records on the request span. An application's own routes that serve connected clients, such as a download a tool links to, join it through `anubis::reporting::report_as(router, Source::Mcp)`.

## Roadmap

- **Prompts**, the protocol's third primitive, when an application needs one.
- **Input mid-task**: a task that moves to `input_required` and takes its answers through `tasks/update`.
- **Directory reads** (`resources/directory/read`) for skills, which the manifest already answers for every host that reads it.
