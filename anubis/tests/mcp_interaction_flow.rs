//! The 2026-07-28 interaction features, end to end: asking the person for
//! input mid-call, long calls as tasks, and resources and skills.
//!
//! Every request here speaks the 2026-07-28 revision, the one these features
//! belong to: each carries its own `_meta` with the client's capabilities, so
//! a test that leaves a capability out is a client that never declared it.
//! The tools are the harness's (`Harness::tools`), which fall back the way the
//! framework's documentation asks every tool to when a client cannot do what
//! the tool would prefer.
//!
//! Requires `DATABASE_URL`; without it each test logs a skip and passes. CI
//! always provides one.

mod support;

use serde_json::{Value, json};
use uuid::Uuid;

use support::console;
use support::oauth::{
    Connection, MetadataDocument, OPERATOR_RESOURCE, connect, connect_to, mcp, mcp_at,
};
use support::{Harness, TestDatabase, register};

/// A signed-up person with a client connected to `/mcp` holding `scope`.
async fn connected(harness: &Harness, scope: &str) -> Connection {
    let router = &harness.router;
    let cookie = register(
        router,
        &format!("interaction-{}@example.com", Uuid::new_v4()),
    )
    .await;
    let document = MetadataDocument::serve("Claude Code");
    connect(router, &cookie, &document.client_id, scope).await
}

/// The client capabilities a request declares, under the 2026 `_meta` key.
fn declaring(capabilities: &Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "claude-code", "version": "3.0.0" },
        "io.modelcontextprotocol/clientCapabilities": capabilities,
    })
}

/// Sends one 2026-07-28 request, with the headers that revision requires.
///
/// `name` is the request's `Mcp-Name`: the tool for `tools/call`, the URI for
/// `resources/read`, the task for `tasks/*`.
async fn request(
    harness: &Harness,
    token: &str,
    method: &str,
    name: Option<&str>,
    mut params: Value,
    capabilities: &Value,
) -> Value {
    params["_meta"] = declaring(capabilities);
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut headers = vec![
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", method),
    ];
    if let Some(name) = name {
        headers.push(("mcp-name", name));
    }
    let (status, _headers, answer) = mcp(&harness.router, Some(token), &message, &headers).await;
    // A protocol error may come with a 4xx, as rmcp answers a missing client
    // capability; anything else must be a success.
    assert!(
        status.is_success() || answer.get("error").is_some(),
        "{method} answered {status}: {answer}",
    );
    answer
}

async fn call_tool(
    harness: &Harness,
    token: &str,
    tool: &str,
    arguments: Value,
    capabilities: &Value,
    retry: Option<(&Value, &str)>,
) -> Value {
    let mut params = json!({ "name": tool, "arguments": arguments });
    if let Some((responses, state)) = retry {
        params["inputResponses"] = responses.clone();
        params["requestState"] = json!(state);
    }
    request(
        harness,
        token,
        "tools/call",
        Some(tool),
        params,
        capabilities,
    )
    .await
}

#[tokio::test]
async fn a_tool_asks_for_input_and_finishes_on_the_retry() {
    let Some(database) = TestDatabase::create("mcp_elicit").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let writer = connected(&harness, "notes:read notes:write").await;
    let token = &writer.access_token;
    let forms = json!({ "elicitation": { "form": {} } });
    let arguments = json!({ "text": "hello" });

    // The first call asks, and carries what it decided in a sealed state.
    let answer = call_tool(
        &harness,
        token,
        "confirm_note",
        arguments.clone(),
        &forms,
        None,
    )
    .await;
    let asked = &answer["result"];
    assert_eq!(asked["resultType"], "input_required", "{answer}");
    assert_eq!(
        asked["inputRequests"]["confirm"]["method"],
        "elicitation/create"
    );
    assert_eq!(asked["inputRequests"]["confirm"]["params"]["mode"], "form");
    let state = asked["requestState"]
        .as_str()
        .expect("a sealed state")
        .to_owned();

    // The retry brings the person's answer and finishes.
    let responses = json!({ "confirm": { "action": "accept", "content": { "note": "go" } } });
    let answer = call_tool(
        &harness,
        token,
        "confirm_note",
        arguments.clone(),
        &forms,
        Some((&responses, &state)),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({ "written": "hello", "note": "go", "carried": { "asked": true } }),
    );

    // The same state, for other arguments, another person, or tampered with,
    // is refused, and the refusal says to start again.
    let other_arguments = call_tool(
        &harness,
        token,
        "confirm_note",
        json!({ "text": "changed" }),
        &forms,
        Some((&responses, &state)),
    )
    .await;
    assert_eq!(
        other_arguments["result"]["isError"], true,
        "{other_arguments}"
    );

    let stranger = connected(&harness, "notes:read notes:write").await;
    let stolen = call_tool(
        &harness,
        &stranger.access_token,
        "confirm_note",
        arguments.clone(),
        &forms,
        Some((&responses, &state)),
    )
    .await;
    assert_eq!(stolen["result"]["isError"], true, "{stolen}");

    let mut tampered = state.clone();
    tampered.insert(5, 'x');
    let forged = call_tool(
        &harness,
        token,
        "confirm_note",
        arguments.clone(),
        &forms,
        Some((&responses, &tampered)),
    )
    .await;
    assert_eq!(forged["result"]["isError"], true, "{forged}");

    // A declined form is an answer too.
    let declined = json!({ "confirm": { "action": "decline" } });
    let answer = call_tool(
        &harness,
        token,
        "confirm_note",
        arguments,
        &forms,
        Some((&declined, &state)),
    )
    .await;
    assert_eq!(
        answer["result"]["structuredContent"]["written"],
        Value::Null
    );
}

#[tokio::test]
async fn a_tool_reads_the_modes_a_client_declared_and_falls_back() {
    let Some(database) = TestDatabase::create("mcp_elicit_modes").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let reader = connected(&harness, "notes:read").await;
    let token = &reader.access_token;

    // A client declaring URL mode is sent to the page.
    let pages = json!({ "elicitation": { "url": {} } });
    let answer = call_tool(&harness, token, "connect_key", json!({}), &pages, None).await;
    let asked = &answer["result"]["inputRequests"]["key"]["params"];
    assert_eq!(asked["mode"], "url", "{answer}");
    assert_eq!(asked["url"], support::interaction::KEYS_PAGE);

    // An empty elicitation capability is form mode alone, so the tool falls
    // back to telling the person where to go.
    for capabilities in [json!({ "elicitation": {} }), json!({})] {
        let answer = call_tool(
            &harness,
            token,
            "connect_key",
            json!({}),
            &capabilities,
            None,
        )
        .await;
        assert_eq!(answer["result"]["resultType"], "complete", "{answer}");
        assert_eq!(
            answer["result"]["structuredContent"]["open"],
            support::interaction::KEYS_PAGE,
        );
    }
}

#[tokio::test]
async fn a_long_call_is_a_task_for_a_client_that_declared_tasks() {
    let Some(database) = TestDatabase::create("mcp_tasks").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let reader = connected(&harness, "notes:read").await;
    let token = &reader.access_token;
    let tasks = json!({ "extensions": { "io.modelcontextprotocol/tasks": {} } });

    // Without the extension, the tool answers a status to ask again for.
    let answer = call_tool(&harness, token, "long_note", json!({}), &json!({}), None).await;
    assert_eq!(
        answer["result"]["structuredContent"]["status"], "queued",
        "{answer}"
    );

    // With it, a task the client polls.
    let answer = call_tool(&harness, token, "long_note", json!({}), &tasks, None).await;
    assert_eq!(answer["result"]["resultType"], "task", "{answer}");
    let task_id = answer["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let poll = |token: &str, capabilities: &Value| {
        let params = json!({ "taskId": task_id });
        let token = token.to_owned();
        let capabilities = capabilities.clone();
        let harness = harness.clone();
        let task_id = task_id.clone();
        async move {
            request(
                &harness,
                &token,
                "tasks/get",
                Some(&task_id),
                params,
                &capabilities,
            )
            .await
        }
    };

    let working = poll(token, &tasks).await;
    assert_eq!(working["result"]["status"], "working", "{working}");
    assert_eq!(working["result"]["pollIntervalMs"], 5000);

    // Somebody else's connection reads a task that does not exist.
    let stranger = connected(&harness, "notes:read").await;
    let foreign = poll(&stranger.access_token, &tasks).await;
    assert_eq!(foreign["error"]["code"], -32602, "{foreign}");

    // A client that stopped declaring the extension is told it must.
    let undeclared = poll(token, &json!({})).await;
    assert_eq!(undeclared["error"]["code"], -32021, "{undeclared}");

    // The application's job finishes it, and the next poll reads the answer.
    let id: Uuid = task_id.parse().expect("a task id is a UUID");
    let mut connection = harness.pool.get().await.expect("a connection");
    anubis::mcp::tasks::report(&mut connection, id, "Halfway there")
        .await
        .expect("a report lands");
    let reported = poll(token, &tasks).await;
    assert_eq!(reported["result"]["statusMessage"], "Halfway there");
    let finished = anubis::mcp::tasks::complete(&mut connection, id, Ok(json!({ "written": 1 })))
        .await
        .expect("the task completes");
    assert!(finished);
    let completed = poll(token, &tasks).await;
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    assert_eq!(
        completed["result"]["result"]["structuredContent"],
        json!({ "written": 1 })
    );
    // A job that runs twice cannot replace the answer.
    assert!(
        !anubis::mcp::tasks::complete(&mut connection, id, Ok(json!({ "written": 2 })))
            .await
            .expect("the second completion is a no-op")
    );

    // Cancelling is recorded for the job to see.
    let answer = call_tool(&harness, token, "long_note", json!({}), &tasks, None).await;
    let second = answer["result"]["taskId"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let cancelled = request(
        &harness,
        token,
        "tasks/cancel",
        Some(&second),
        json!({ "taskId": second }),
        &tasks,
    )
    .await;
    assert!(cancelled.get("error").is_none(), "{cancelled}");
    let second: Uuid = second.parse().expect("a task id is a UUID");
    assert!(
        anubis::mcp::tasks::is_cancelled(&mut connection, second)
            .await
            .expect("the task is read")
    );
}

#[tokio::test]
async fn an_endpoint_serves_its_resources_and_skills() {
    let Some(database) = TestDatabase::create("mcp_skills").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let reader = connected(&harness, "notes:read").await;
    let token = &reader.access_token;
    let skills = json!({ "extensions": { "io.modelcontextprotocol/skills": {} } });

    let discovered = request(&harness, token, "server/discover", None, json!({}), &skills).await;
    let capabilities = &discovered["result"]["capabilities"];
    assert!(capabilities["resources"].is_object(), "{discovered}");
    assert!(
        capabilities["extensions"]["io.modelcontextprotocol/skills"].is_object(),
        "{discovered}",
    );
    assert!(
        capabilities["extensions"]["io.modelcontextprotocol/tasks"].is_object(),
        "{discovered}",
    );

    let listed = request(&harness, token, "skills/list", None, json!({}), &skills).await;
    let skill = &listed["result"]["skills"][0];
    assert_eq!(skill["uri"], "skill://notes/SKILL.md", "{listed}");
    assert_eq!(skill["frontmatter"]["name"], "notes");
    assert_eq!(skill["resources"].as_array().map(Vec::len), Some(2));

    let got = request(
        &harness,
        token,
        "skills/get",
        None,
        json!({ "uri": "skill://notes/SKILL.md" }),
        &skills,
    )
    .await;
    assert_eq!(got["result"]["skill"], *skill);

    let uri = "skill://notes/references/style.md";
    let read = request(
        &harness,
        token,
        "resources/read",
        Some(uri),
        json!({ "uri": uri }),
        &skills,
    )
    .await;
    assert_eq!(
        read["result"]["contents"][0]["text"],
        support::interaction::STYLE_GUIDE
    );

    let resources = request(&harness, token, "resources/list", None, json!({}), &skills).await;
    let uris: Vec<&str> = resources["result"]["resources"]
        .as_array()
        .expect("a resource list")
        .iter()
        .filter_map(|resource| resource["uri"].as_str())
        .collect();
    assert_eq!(uris, ["notes://style"], "{resources}");

    let missing = request(
        &harness,
        token,
        "resources/read",
        Some("notes://missing"),
        json!({ "uri": "notes://missing" }),
        &skills,
    )
    .await;
    assert_eq!(missing["error"]["code"], -32602, "{missing}");
}

#[tokio::test]
async fn an_endpoint_that_never_offered_tasks_answers_none() {
    let Some(database) = TestDatabase::create("mcp_tasks_unoffered").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let router = &harness.router;
    let cookie = register(router, &format!("console-{}@example.com", Uuid::new_v4())).await;
    let document = MetadataDocument::serve("Claude Code");
    let operator = connect_to(
        router,
        &cookie,
        &document.client_id,
        "console:read",
        OPERATOR_RESOURCE,
    )
    .await;
    let capabilities = json!({
        "elicitation": { "form": {} },
        "extensions": { "io.modelcontextprotocol/tasks": {} },
    });
    let mut params = json!({ "name": "probe_abilities", "arguments": {} });
    params["_meta"] = declaring(&capabilities);
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let headers = [
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", "probe_abilities"),
    ];

    // The console endpoint's registry never offered tasks, so a client
    // declaring them is not handed one it could never poll; its form mode,
    // which needs nothing of the endpoint, still counts.
    let (status, _headers, answer) = mcp_at(
        router,
        console::PATH,
        Some(&operator.access_token),
        &message,
        &headers,
    )
    .await;
    assert!(status.is_success(), "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"],
        json!({ "tasks": false, "form": true }),
    );
}
