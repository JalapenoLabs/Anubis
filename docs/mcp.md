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

`Answer` is what a tool answers when it succeeds; a JSON value is one already, which is why `Ok(json!(...))` needs nothing more. `Answer::text` answers text with no structured content. Each `ResourceLink` is a `resource_link` content block after the structured content's text.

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

## Roadmap

- **Resources and prompts**, the protocol's other two primitives, when an application needs them.
