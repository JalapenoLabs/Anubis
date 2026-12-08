//! The MCP endpoints, end to end: the challenge, both protocol eras, tools,
//! and the second endpoint beside the first.
//!
//! A client that has never connected reads the `401` and its challenge; once
//! connected it speaks either revision: the 2025 `initialize` handshake that
//! shipped clients send, or the stateless 2026-07-28 revision with its
//! `server/discover`. Tool calls run as the person, under the scopes they
//! granted, a missing scope is a step-up challenge, and nothing about the
//! endpoint answers a session cookie. The operator endpoint at `/mcp/operator`
//! binds its own tokens, offers its own scopes, and runs the operator routes
//! as its caller.
//!
//! Requires `DATABASE_URL`; without it each test logs a skip and passes. CI
//! always provides one.

mod support;

use anubis::schema::{audit_events, users};
use axum::body::Body;
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use axum::http::{Request, StatusCode};
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use support::console;
use support::oauth::{
    APP_HOST, Connection, MetadataDocument, OPERATOR_RESOURCE, RESOURCE, authorize,
    authorize_params_for, connect, connect_to, decide, exchange_for, mcp, mcp_at, mcp_with_cookie,
    param,
};
use support::{Harness, TestDatabase, register, send};

/// A signed-up person with a connected client holding `scope`.
async fn connected(harness: &Harness, scope: &str) -> Connection {
    let router = &harness.router;
    let cookie = register(router, &format!("mcp-{}@example.com", Uuid::new_v4())).await;
    let document = MetadataDocument::serve("Claude Code");
    connect(router, &cookie, &document.client_id, scope).await
}

/// An operator, signed up and granted the suites' platform role, with a
/// client connected to the operator endpoint holding `scope`.
async fn connected_operator(harness: &Harness, scope: &str) -> (String, Connection) {
    let router = &harness.router;
    let email = format!("operator-{}@example.com", Uuid::new_v4());
    let cookie = register(router, &email).await;
    promote(harness, &email).await;
    let document = MetadataDocument::serve("Claude Code");
    let connection = connect_to(
        router,
        &cookie,
        &document.client_id,
        scope,
        OPERATOR_RESOURCE,
    )
    .await;
    (email, connection)
}

/// Grants `email` the suites' platform role, as an operator's user manager
/// would.
async fn promote(harness: &Harness, email: &str) {
    let mut connection = harness.pool.get().await.expect("a connection");
    diesel::update(users::table.filter(users::email.eq(email)))
        .set(users::platform_roles.eq(vec!["operator".to_owned()]))
        .execute(&mut connection)
        .await
        .expect("the role is granted");
}

fn call(name: &str, arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
}

/// The names `tools/list` answered, in order.
fn listed(answer: &Value) -> Vec<&str> {
    answer["result"]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect()
}

#[tokio::test]
async fn a_client_that_has_not_connected_is_told_where_to_sign_in() {
    let Some(database) = TestDatabase::create("mcp_challenge").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    let (status, headers, _body) = mcp(router, None, &list, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers["www-authenticate"],
        "Bearer resource_metadata=\"http://127.0.0.1:3000/.well-known/oauth-protected-resource/mcp\", \
         scope=\"notes:read notes:write\"",
    );

    let (status, headers, _body) = mcp(router, Some("not-a-token"), &list, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        headers["www-authenticate"]
            .to_str()
            .expect("a visible header")
            .contains("error=\"invalid_token\""),
    );

    // A browser session is not a connection.
    let cookie = register(router, &format!("cookie-{}@example.com", Uuid::new_v4())).await;
    assert_eq!(
        mcp_with_cookie(router, &cookie, &list).await,
        StatusCode::UNAUTHORIZED,
    );

    // The operator endpoint names its own metadata and its own scopes.
    let (status, headers, _body) = mcp_at(router, console::PATH, None, &list, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers["www-authenticate"],
        "Bearer resource_metadata=\"http://127.0.0.1:3000/.well-known/oauth-protected-resource/mcp/operator\", \
         scope=\"console:read console:write\"",
    );
}

#[tokio::test]
async fn a_2025_client_initializes_lists_and_calls() {
    let Some(database) = TestDatabase::create("mcp_legacy").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let connection = connected(&harness, "notes:read notes:write").await;
    let token = Some(connection.access_token.as_str());

    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "claude-code", "version": "2.1.231" },
        },
    });
    let (status, _headers, answer) = mcp(router, token, &initialize, &[]).await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(answer["result"]["serverInfo"]["name"], "Anubis test");
    assert!(answer["result"]["capabilities"]["tools"].is_object());

    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let (status, _headers, _body) = mcp(
        router,
        token,
        &initialized,
        &[("mcp-protocol-version", "2025-11-25")],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let (status, _headers, answer) = mcp(
        router,
        token,
        &list,
        &[("mcp-protocol-version", "2025-11-25")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(
        listed(&answer),
        [
            "whoami",
            "write_note",
            "read_machine",
            "share_note",
            "misreport",
            "confirm_note",
            "connect_key",
            "long_note",
        ],
    );
    assert_eq!(
        answer["result"]["tools"][1]["inputSchema"]["required"],
        json!(["text"]),
    );

    let (status, _headers, answer) = mcp(
        router,
        token,
        &call("whoami", &json!({})),
        &[("mcp-protocol-version", "2025-11-25")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["isError"], false);
    assert_eq!(
        answer["result"]["structuredContent"]["client"],
        "Claude Code"
    );
}

#[tokio::test]
async fn a_2026_client_discovers_without_a_handshake() {
    let Some(database) = TestDatabase::create("mcp_modern").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let connection = connected(&harness, "").await;

    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "codex", "version": "1.0.0" },
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let discover = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server/discover",
        "params": { "_meta": meta },
    });
    let (status, _headers, answer) = mcp(
        router,
        Some(&connection.access_token),
        &discover,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "server/discover"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert!(
        answer["result"]["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.contains(&json!("2026-07-28"))),
        "body: {answer}",
    );
    assert!(answer["result"]["capabilities"]["tools"].is_object());

    let whoami = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "whoami", "arguments": {}, "_meta": meta },
    });
    let (status, _headers, answer) = mcp(
        router,
        Some(&connection.access_token),
        &whoami,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/call"),
            ("mcp-name", "whoami"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(
        answer["result"]["structuredContent"]["client"],
        "Claude Code"
    );
}

#[tokio::test]
async fn a_connection_sees_the_tools_it_may_call_and_steps_up_for_the_rest() {
    let Some(database) = TestDatabase::create("mcp_scopes").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let note = call("write_note", &json!({ "text": "hello" }));
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    // A reader is not shown the tool it cannot call.
    let reader = connected(&harness, "notes:read").await;
    let (status, _headers, answer) = mcp(router, Some(&reader.access_token), &list, &[]).await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(
        listed(&answer),
        [
            "whoami",
            "read_machine",
            "share_note",
            "misreport",
            "connect_key",
            "long_note",
        ],
    );
    assert_eq!(
        answer["result"]["tools"][2]["annotations"]["readOnlyHint"], true,
        "body: {answer}",
    );
    assert_eq!(
        answer["result"]["tools"][2]["outputSchema"]["required"],
        json!(["expires_in"]),
    );

    // Calling it anyway is the step-up challenge, naming what it needs.
    let (status, headers, _body) = mcp(router, Some(&reader.access_token), &note, &[]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        headers["www-authenticate"],
        "Bearer resource_metadata=\"http://127.0.0.1:3000/.well-known/oauth-protected-resource/mcp\", \
         error=\"insufficient_scope\", scope=\"notes:write\"",
    );

    let writer = connected(&harness, "notes:read notes:write").await;
    let (status, _headers, answer) = mcp(router, Some(&writer.access_token), &note, &[]).await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["isError"], false);
    assert_eq!(answer["result"]["structuredContent"]["written"], "hello");

    // Arguments are held to the input schema before the tool runs.
    let (status, _headers, answer) = mcp(
        router,
        Some(&writer.access_token),
        &call("write_note", &json!({ "text": 42 })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    // A tool error rather than a protocol error, so the model can correct
    // itself from the message.
    assert_eq!(answer["result"]["isError"], true, "body: {answer}");
    assert!(
        answer["result"]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("/text")),
        "the refusal names the argument: {answer}",
    );

    let (status, _headers, answer) = mcp(
        router,
        Some(&writer.access_token),
        &call("no_such_tool", &json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["error"]["code"], -32602);
}

#[tokio::test]
async fn an_answer_carries_links_and_is_held_to_its_output_schema() {
    let Some(database) = TestDatabase::create("mcp_answers").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let reader = connected(&harness, "notes:read").await;

    let (status, _headers, answer) = mcp(
        router,
        Some(&reader.access_token),
        &call("share_note", &json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({ "expires_in": 300 })
    );
    assert_eq!(
        answer["result"]["content"][1],
        json!({
            "type": "resource_link",
            "uri": "https://storage.example.com/note.txt?signature=abc",
            "name": "note.txt",
            "description": "The link lasts five minutes.",
            "mimeType": "text/plain",
        }),
    );

    // A tool answering what its own schema refuses is a bug of the server's,
    // answered with the generic sentence rather than the broken answer.
    let (status, _headers, answer) = mcp(
        router,
        Some(&reader.access_token),
        &call("misreport", &json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["isError"], true, "body: {answer}");
    assert!(
        answer["result"].get("structuredContent").is_none(),
        "{answer}"
    );
    assert_eq!(
        answer["result"]["content"][0]["text"],
        "Something went wrong on our side.",
    );
}

#[tokio::test]
async fn a_token_for_one_endpoint_is_refused_at_the_other() {
    let Some(database) = TestDatabase::create("mcp_resources").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    let entrant = connected(&harness, "notes:read").await;
    let (_email, operator) = connected_operator(&harness, "console:read").await;

    // Each token works where it was issued for.
    let (status, _headers, _answer) = mcp(router, Some(&entrant.access_token), &list, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _headers, answer) = mcp_at(
        router,
        console::PATH,
        Some(&operator.access_token),
        &list,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(
        listed(&answer),
        [
            "whoami",
            "read_ledger",
            "read_session_route",
            "read_ledger_with_cookie",
            "read_broken_ledger",
            "probe_abilities",
        ],
    );

    // And nowhere else, in either direction, exactly like an unknown token.
    let (status, headers, _answer) = mcp_at(
        router,
        console::PATH,
        Some(&entrant.access_token),
        &list,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let challenge = headers["www-authenticate"]
        .to_str()
        .expect("a visible header");
    assert!(
        challenge.contains("oauth-protected-resource/mcp/operator"),
        "{challenge}"
    );
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");

    let (status, headers, _answer) = mcp(router, Some(&operator.access_token), &list, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        headers["www-authenticate"]
            .to_str()
            .expect("a visible header")
            .contains("error=\"invalid_token\""),
    );

    // Each endpoint publishes its own metadata, and the authorization server
    // offers every scope.
    let (status, _headers, metadata) = send(
        router,
        "GET",
        "/.well-known/oauth-protected-resource/mcp/operator",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(metadata["resource"], OPERATOR_RESOURCE);
    assert_eq!(
        metadata["scopes_supported"],
        json!(["console:read", "console:write"])
    );
}

#[tokio::test]
async fn consent_is_asked_and_tokens_are_bound_per_endpoint() {
    let Some(database) = TestDatabase::create("mcp_consent").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let cookie = register(router, &format!("consent-{}@example.com", Uuid::new_v4())).await;
    let document = MetadataDocument::serve("Claude Code");
    let operator_params =
        |scope: &str| authorize_params_for(&document.client_id, scope, OPERATOR_RESOURCE);

    // The public endpoint's scope is no scope at all on the operator one.
    let refused = authorize(router, &operator_params("notes:read")).await;
    assert_eq!(param(&refused, "error").as_deref(), Some("invalid_scope"));

    // The consent screen lists the operator scopes asked for, and only them.
    let consent = authorize(router, &operator_params("console:read")).await;
    let request_id = param(&consent, "request").expect("the consent screen opens");
    let (status, _headers, shown) = send(
        router,
        "GET",
        &format!("/oauth/requests/{request_id}"),
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {shown}");
    assert_eq!(
        shown["scopes"],
        json!([{ "name": "console:read", "description": "Read the operator console as you" }]),
    );

    // A code approved for the operator endpoint is not exchanged for the
    // public one, and naming the wrong resource does not spend it.
    let callback = decide(router, &cookie, &request_id, true).await;
    let code = param(&callback, "code").expect("an approval delivers a code");
    let (status, refused) = exchange_for(router, &document.client_id, &code, RESOURCE).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {refused}");
    assert_eq!(refused["error"], "invalid_target");
    let (status, tokens) =
        exchange_for(router, &document.client_id, &code, OPERATOR_RESOURCE).await;
    assert_eq!(status, StatusCode::OK, "body: {tokens}");
    assert_eq!(tokens["scope"], "console:read");
}

#[tokio::test]
async fn a_tool_runs_an_operator_route_as_its_caller_and_is_audited() {
    let Some(database) = TestDatabase::create("mcp_dispatch").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let (email, operator) = connected_operator(&harness, "console:read console:write").await;
    let token = Some(operator.access_token.as_str());
    let at = |message: Value| async move {
        let (status, _headers, answer) = mcp_at(router, console::PATH, token, &message, &[]).await;
        assert_eq!(status, StatusCode::OK, "body: {answer}");
        answer
    };

    // The route's own guard admits the person the client acts for.
    let answer = at(call("read_ledger", &json!({}))).await;
    assert_eq!(answer["result"]["isError"], false, "body: {answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({ "operator": email, "client": "Claude Code" }),
    );

    // A write the route audits names the person and the client.
    let answer = at(call(
        "add_ledger_entry",
        &json!({ "note": "rerun the queue" }),
    ))
    .await;
    assert_eq!(answer["result"]["isError"], false, "body: {answer}");
    let recorded: Uuid = answer["result"]["structuredContent"]["recorded"]
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .expect("the route answers the event it recorded");
    let mut connection = harness.pool.get().await.expect("a connection");
    let (action, actor, client): (String, Option<String>, Option<String>) = audit_events::table
        .find(recorded)
        .select((
            audit_events::action,
            audit_events::actor_name,
            audit_events::connected_client,
        ))
        .first(&mut connection)
        .await
        .expect("the event is recorded");
    assert_eq!(action, console::ENTRY_ADDED);
    assert_eq!(actor.as_deref(), Some(email.as_str()));
    assert_eq!(client.as_deref(), Some("Claude Code"));

    // A route only a browser session reaches stays closed to a client.
    let answer = at(call("read_session_route", &json!({}))).await;
    assert_eq!(answer["result"]["isError"], true, "body: {answer}");
    assert_eq!(
        answer["result"]["content"][0]["text"],
        "You are not signed in."
    );

    // Somebody else's session cookie on a dispatched request changes nothing:
    // the person the client acts for is the only credential it carries.
    let other = register(router, &format!("other-{}@example.com", Uuid::new_v4())).await;
    let answer = at(call("read_ledger_with_cookie", &json!({ "cookie": other }))).await;
    assert_eq!(
        answer["result"]["structuredContent"]["status"], 200,
        "body: {answer}"
    );
    assert_eq!(
        answer["result"]["structuredContent"]["body"]["operator"],
        email
    );

    // The route's guard still decides: a person who is no operator, holding
    // the same scopes, reads the guard's answer.
    let bystander_email = format!("bystander-{}@example.com", Uuid::new_v4());
    let bystander_cookie = register(router, &bystander_email).await;
    let document = MetadataDocument::serve("Claude Code");
    let bystander = connect_to(
        router,
        &bystander_cookie,
        &document.client_id,
        "console:read",
        OPERATOR_RESOURCE,
    )
    .await;
    let (status, _headers, answer) = mcp_at(
        router,
        console::PATH,
        Some(&bystander.access_token),
        &call("read_ledger", &json!({})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["isError"], true, "body: {answer}");
}

#[tokio::test]
async fn the_principal_a_tool_dispatches_with_cannot_be_sent_from_outside() {
    let Some(database) = TestDatabase::create("mcp_dispatch_outside").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (email, operator) = connected_operator(&harness, "console:read console:write").await;
    let served = support::serve(anubis::server::harden(
        harness.router.clone(),
        harness.pool.clone(),
        &Harness::config(),
    ));
    let client = reqwest::Client::new();
    let ledger = format!("http://{served}/operator/ledger");

    // Every way a request from outside could try to claim a connected client:
    // nothing, the operator's own valid MCP token, and headers and cookies
    // named after the principal. None of them is a session, so the route's
    // guard refuses each before it looks any further.
    let bearer = format!("Bearer {}", operator.access_token);
    let attempts: [&[(&str, &str)]; 5] = [
        &[],
        &[("authorization", &bearer)],
        &[
            ("authorization", &bearer),
            ("x-connected-client", "Claude Code"),
        ],
        &[("connected-client", &email), ("x-anubis-principal", &email)],
        &[(
            "cookie",
            "connected_client=Claude%20Code; anubis_principal=operator",
        )],
    ];
    for headers in attempts {
        let mut request = client.get(&ledger);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.expect("the server answers");
        assert_eq!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{headers:?} must not reach the route",
        );
    }

    // The same route, run by a tool for the same person, is admitted.
    let call_over_socket = |message: Value| {
        client
            .post(format!("http://{served}{}", console::PATH))
            .header("host", APP_HOST)
            .header("authorization", &bearer)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(serde_json::to_vec(&message).expect("the call serializes"))
            .send()
    };
    let response = call_over_socket(call("read_ledger", &json!({})))
        .await
        .expect("the server answers");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let bytes = response.bytes().await.expect("the answer arrives");
    let answer: Value = serde_json::from_slice(&bytes).expect("a JSON answer");
    assert_eq!(
        answer["result"]["structuredContent"]["operator"], email,
        "{answer}"
    );

    // What the dispatched request carried over from the tool call's own: the
    // route's audit row names the MCP request's id and the client's address.
    let response = call_over_socket(call("add_ledger_entry", &json!({ "note": "outside" })))
        .await
        .expect("the server answers");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .expect("a hardened answer carries its request id")
        .to_owned();
    let bytes = response.bytes().await.expect("the answer arrives");
    let answer: Value = serde_json::from_slice(&bytes).expect("a JSON answer");
    let recorded: Uuid = answer["result"]["structuredContent"]["recorded"]
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .expect("the route answers the event it recorded");
    let mut connection = harness.pool.get().await.expect("a connection");
    let (recorded_request, address, client): (Option<String>, Option<String>, Option<String>) =
        audit_events::table
            .find(recorded)
            .select((
                audit_events::request_id,
                audit_events::ip_address,
                audit_events::connected_client,
            ))
            .first(&mut connection)
            .await
            .expect("the event is recorded");
    assert_eq!(recorded_request.as_deref(), Some(request_id.as_str()));
    assert_eq!(address.as_deref(), Some("127.0.0.1"));
    assert_eq!(client.as_deref(), Some("Claude Code"));
}

#[tokio::test]
async fn the_transport_refuses_other_hosts_origins_and_methods() {
    let Some(database) = TestDatabase::create("mcp_transport").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let connection = connected(&harness, "").await;
    let list = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .expect("the message serializes");

    let send = |host: &'static str, origin: Option<&'static str>, method: &'static str| {
        let mut builder = Request::builder()
            .method(method)
            .uri("/mcp")
            .header(HOST, host)
            .header(AUTHORIZATION, format!("Bearer {}", connection.access_token))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream");
        if let Some(origin) = origin {
            builder = builder.header(ORIGIN, origin);
        }
        let request = builder
            .body(Body::from(list.clone()))
            .expect("the request builds");
        harness.router.clone().oneshot(request)
    };

    // A DNS-rebinding page reaches this server under a name it does not own.
    let rebound = send("evil.example", None, "POST").await.expect("an answer");
    assert!(rebound.status().is_client_error(), "{}", rebound.status());

    let cross_origin = send(APP_HOST, Some("https://evil.example"), "POST")
        .await
        .expect("an answer");
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);

    let same_origin = send(APP_HOST, Some("http://127.0.0.1:3000"), "POST")
        .await
        .expect("an answer");
    assert_eq!(same_origin.status(), StatusCode::OK);

    let stream = send(APP_HOST, None, "GET").await.expect("an answer");
    assert_eq!(stream.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn connections_name_their_endpoint_and_one_endpoint_is_revoked_alone() {
    let Some(database) = TestDatabase::create("mcp_revoke_resource").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let email = format!("demoted-{}@example.com", Uuid::new_v4());
    let cookie = register(router, &email).await;
    let document = MetadataDocument::serve("Claude Code");
    let entrant = connect(router, &cookie, &document.client_id, "notes:read").await;
    let operator = connect_to(
        router,
        &cookie,
        &document.client_id,
        "console:read",
        OPERATOR_RESOURCE,
    )
    .await;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    // The account's listing says which endpoint each connection reaches.
    let (status, _headers, listed) =
        send(router, "GET", "/oauth/connections", None, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {listed}");
    let mut endpoints: Vec<(String, String)> = listed["connections"]
        .as_array()
        .expect("a list of connections")
        .iter()
        .map(|connection| {
            (
                connection["resource"]["path"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                connection["resource"]["url"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect();
    endpoints.sort();
    assert_eq!(
        endpoints,
        [
            ("/mcp".to_owned(), RESOURCE.to_owned()),
            (console::PATH.to_owned(), OPERATOR_RESOURCE.to_owned()),
        ],
    );

    // Ending the person's standing on the console, as a demotion does, ends
    // that connection and leaves the other one working.
    let mut connection = harness.pool.get().await.expect("a connection");
    let user_id: Uuid = users::table
        .filter(users::email.eq(&email))
        .select(users::id)
        .first(&mut connection)
        .await
        .expect("the account exists");
    let ended = harness
        .authorization
        .for_resource(console::PATH)
        .revoke_grants(&mut connection, &anubis::audit::Context::system(), user_id)
        .await
        .expect("the console's grants end");
    assert_eq!(ended, 1);

    let (status, _headers, _answer) = mcp_at(
        router,
        console::PATH,
        Some(&operator.access_token),
        &list,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _headers, answer) = mcp(router, Some(&entrant.access_token), &list, &[]).await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");

    let revoked: i64 = audit_events::table
        .filter(audit_events::action.eq("oauth.revoked"))
        .filter(audit_events::subject_type.eq("OauthGrant"))
        .count()
        .get_result(&mut connection)
        .await
        .expect("the log is read");
    assert_eq!(revoked, 1, "the revocation is recorded once");
    let (status, _headers, listed) =
        send(router, "GET", "/oauth/connections", None, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        listed["connections"].as_array().map(Vec::len),
        Some(1),
        "{listed}"
    );
    assert_eq!(listed["connections"][0]["resource"]["path"], "/mcp");
}
