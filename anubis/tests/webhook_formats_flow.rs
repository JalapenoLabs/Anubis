//! Declared events, resource filters, and the three formats, end to end.
//!
//! An application declares two events of its own, gates endpoints the way a
//! product selling webhooks as an add-on does, and subscribes endpoints for
//! one record in each format. Emitting about one record, about another, and
//! about nothing then reaches exactly the endpoints each event belongs to,
//! signed as JSON or rendered for Discord and Slack.
//!
//! Discord and Slack are never called. Outside production a chat endpoint may
//! point anywhere, so the "Discord" and "Slack" endpoints here are loopback
//! receivers that record what they were sent, and the assertions read those
//! bodies the way the two services would.
//!
//! The suite takes a database of its own, because a worker claims every
//! delivery job in its database and this one renders with declarations the
//! other webhook narrative does not have. Requires `DATABASE_URL`; without it
//! the test logs a skip and passes.

mod support;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anubis::chat::{ChatMessage, Tone};
use anubis::jobs::Worker;
use anubis::schema::{team_memberships, teams, users, webhook_deliveries};
use anubis::webhooks::{
    self, Admission, Candidate, DeliverWebhook, EndpointGate, Endpoints, EventType, Events,
    GateFuture, Options, Resource, Scope, signature,
};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use chrono::Utc;
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde_json::{Value, json};
use support::{TestDatabase, register, send};
use uuid::Uuid;

/// Minimal roles: this test authorizes on the admin key, not on models.
const ROLES_YML: &str = "
roles:
  default:
    models: {}
  editor:
    includes: [default]
    models: {}
  billing:
    includes: [default]
    models: {}
  admin:
    includes: [editor, billing]
    models: {}
";

/// How long the worker has to settle the deliveries a step queued.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(20);

/// The refusal the gate gives, which the person reads with the `402`.
const ADD_ON_REFUSAL: &str = "Webhooks on this server need the webhooks add-on.";

/// The refusal for player events on a server with the basic add-on only.
const PLAYER_EVENTS_REFUSAL: &str = "Player events need the full webhooks add-on.";

/// One request a receiver took, kept exactly as it arrived.
#[derive(Debug, Clone)]
struct Received {
    receiver: String,
    /// The rest of the path after the receiver's name.
    path: String,
    headers: HeaderMap,
    body: String,
}

impl Received {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("every receiver is sent JSON")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

type Log = Arc<Mutex<Vec<Received>>>;

fn unlock<Shape>(guarded: &Mutex<Shape>) -> MutexGuard<'_, Shape> {
    guarded.lock().expect("the test lock must not be poisoned")
}

/// Starts one loopback server whose every path records what it was sent.
///
/// `/{receiver}/{*rest}` answers `204`, as Discord's webhook does, and records
/// the request under `receiver`, so one server stands in for every endpoint.
async fn start_receivers() -> (String, Log) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));

    let app = Router::new()
        .route(
            "/{receiver}/{*rest}",
            post(
                async |State(log): State<Log>,
                       Path((receiver, path)): Path<(String, String)>,
                       headers: HeaderMap,
                       body: String| {
                    unlock(&log).push(Received {
                        receiver,
                        path,
                        headers,
                        body,
                    });
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(Arc::clone(&log));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the receivers must bind a loopback port");
    let address = listener
        .local_addr()
        .expect("the receivers must report their address");
    tokio::spawn(async move {
        let _served = axum::serve(listener, app).await;
    });

    (format!("http://{address}"), log)
}

/// What a receiver has taken so far, oldest first.
fn taken_by(log: &Log, receiver: &str) -> Vec<Received> {
    unlock(log)
        .iter()
        .filter(|received| received.receiver == receiver)
        .cloned()
        .collect()
}

/// Admits every endpoint except one for a server that has not bought webhooks,
/// and player events for a server that bought only the basic add-on.
#[derive(Debug)]
struct WebhooksAddOn {
    unpaid: HashSet<Uuid>,
    basic: HashSet<Uuid>,
}

impl EndpointGate for WebhooksAddOn {
    fn admit<'a>(&'a self, candidate: Candidate<'a>) -> GateFuture<'a> {
        Box::pin(async move {
            let server = candidate
                .resource
                .filter(|resource| resource.kind == "server")
                .map(|resource| resource.id);
            if server.is_some_and(|id| self.unpaid.contains(&id)) {
                return Ok(Admission::Refuse(ADD_ON_REFUSAL.to_owned()));
            }
            let wants_players = candidate
                .event_types
                .iter()
                .any(|event| event.starts_with("player."));
            if wants_players && server.is_some_and(|id| self.basic.contains(&id)) {
                return Ok(Admission::Refuse(PLAYER_EVENTS_REFUSAL.to_owned()));
            }
            Ok(Admission::Admit)
        })
    }
}

/// The application's declarations: one event with a renderer, one without.
fn server_events() -> Events {
    Events::new()
        .declare(
            EventType::new(
                "server.started",
                "Server started",
                "A server finished starting.",
            )
            .render(|payload| {
                let name = payload["name"].as_str().unwrap_or("A server");
                ChatMessage::new(format!("{name} started"))
                    .field("Players", "0")
                    .tone(Tone::Success)
            }),
        )
        .declare(EventType::new(
            "player.joined",
            "Player joined",
            "Someone joined a server.",
        ))
}

/// Polls until every delivery has been attempted at least once and none is pending.
async fn settle(connection: &mut AsyncPgConnection) {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    loop {
        let waiting: i64 = webhook_deliveries::table
            .filter(
                webhook_deliveries::status
                    .eq("pending")
                    .or(webhook_deliveries::attempts.eq(0)),
            )
            .count()
            .get_result(connection)
            .await
            .expect("the delivery count must load");
        if waiting == 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{waiting} deliveries never settled"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Subscribes one endpoint and returns the create response's body.
async fn subscribe(router: &Router, cookie: &str, path: &str, request: &Value) -> Value {
    let (status, _headers, body) = send(router, "POST", path, Some(request), Some(cookie)).await;
    assert_eq!(status, StatusCode::CREATED, "{request}: {body}");
    body
}

fn endpoint_id(created: &Value) -> Uuid {
    created["webhook_endpoint"]["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the response carries the endpoint")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one linear narrative: one worker run is what every assertion observes"
)]
async fn filtered_endpoints_hear_only_their_records_events_in_every_format() {
    let Some(database) = TestDatabase::create("webhook_formats_flow").await else {
        eprintln!("skipping webhook_formats_flow: DATABASE_URL is not set");
        return;
    };
    let pool = database.pool().await;
    let mut connection = pool.get().await.expect("a connection must be available");

    let config = anubis::config::AppConfig::from_lookup(|name| match name {
        "ANUBIS_ENV" => Some("test".to_owned()),
        _ => None,
    })
    .expect("test config must parse");
    let roles = anubis::roles::RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
    let (mailer, _outbox) = anubis::mail::Mailer::test();
    let rate_limit = anubis::rate_limit::RateLimiter::new(&config.rate_limit);

    let paid_server = Uuid::new_v4();
    let other_server = Uuid::new_v4();
    let unpaid_server = Uuid::new_v4();
    let options = Options::new().events(server_events()).gate(WebhooksAddOn {
        unpaid: HashSet::from([unpaid_server]),
        basic: HashSet::from([other_server]),
    });

    let router = Router::new()
        .nest(
            "/auth",
            anubis::auth::router(pool.clone(), mailer, &config, &rate_limit),
        )
        .nest(
            "/developers",
            webhooks::router_with(pool.clone(), roles, &config, options.clone()),
        );
    let (receivers, log) = start_receivers().await;

    let run = Uuid::new_v4();
    let admin_email = format!("formats-admin-{run}@example.com");
    let admin = register(&router, &admin_email).await;
    let outsider = register(&router, &format!("formats-outsider-{run}@example.com")).await;

    let admin_id: Uuid = users::table
        .filter(users::email.eq(&admin_email))
        .select(users::id)
        .first(&mut connection)
        .await
        .expect("the admin must exist");
    let team_id: Uuid = teams::table
        .inner_join(
            team_memberships::table.on(team_memberships::team_id
                .eq(teams::id)
                .and(team_memberships::user_id.eq(admin_id))),
        )
        .select(teams::id)
        .first(&mut connection)
        .await
        .expect("the bootstrapped team must exist");
    let developers = format!("/developers/teams/{team_id}");
    let endpoints_path = format!("{developers}/webhook-endpoints");

    // ------------------------------------------------------------------
    // The declared events are listed for a settings screen, label and all.
    // ------------------------------------------------------------------
    let (status, _headers, catalog) = send(
        &router,
        "GET",
        &format!("{developers}/webhook-events"),
        None,
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(catalog["webhook_events"][0]["event_type"], "server.started");
    assert_eq!(catalog["webhook_events"][0]["label"], "Server started");
    assert_eq!(catalog["webhook_events"][1]["event_type"], "player.joined");
    assert_eq!(catalog["formats"], json!(["json", "discord", "slack"]));

    // ------------------------------------------------------------------
    // One server's endpoints, in each format, filtered to that server.
    // ------------------------------------------------------------------
    let both_events = json!(["server.started", "player.joined"]);
    let paid = json!({ "resource_kind": "server", "resource_id": paid_server });
    let with_paid = |extra: Value| {
        let mut request = paid.clone();
        for (key, value) in extra.as_object().expect("an object").clone() {
            request[key] = value;
        }
        request
    };

    let signed = subscribe(
        &router,
        &admin,
        &endpoints_path,
        &with_paid(json!({ "url": format!("{receivers}/json/hooks"), "event_types": both_events })),
    )
    .await;
    let signing_secret = signed["secret"]
        .as_str()
        .expect("a JSON endpoint's secret is handed over once")
        .to_owned();
    assert_eq!(signed["webhook_endpoint"]["format"], "json");
    assert_eq!(signed["webhook_endpoint"]["resource_kind"], "server");

    let discord = subscribe(
        &router,
        &admin,
        &endpoints_path,
        &with_paid(json!({
            "url": format!("{receivers}/discord/api/webhooks/42/discord-token"),
            "event_types": both_events,
            "format": "discord",
        })),
    )
    .await;
    assert_eq!(
        discord["secret"],
        Value::Null,
        "a chat endpoint has no secret to show"
    );
    let shown = discord["webhook_endpoint"]["url"]
        .as_str()
        .expect("the endpoint shows an address");
    assert_eq!(shown, format!("{receivers}/discord/api/webhooks/42/…"));

    let slack = subscribe(
        &router,
        &admin,
        &endpoints_path,
        &with_paid(json!({
            "url": format!("{receivers}/slack/services/T0/B0/slack-token"),
            "event_types": both_events,
            "format": "slack",
        })),
    )
    .await;
    assert_eq!(slack["webhook_endpoint"]["format"], "slack");

    // Another server's endpoint, and one for the whole team.
    let other = subscribe(
        &router,
        &admin,
        &endpoints_path,
        &json!({
            "url": format!("{receivers}/other/hooks"),
            "event_types": ["server.started"],
            "resource_kind": "server",
            "resource_id": other_server,
        }),
    )
    .await;
    let team_wide = subscribe(
        &router,
        &admin,
        &endpoints_path,
        &json!({ "url": format!("{receivers}/team/hooks"), "event_types": ["server.started"] }),
    )
    .await;

    // Listing within one record's scope finds exactly that record's endpoints.
    let (status, _headers, listed) = send(
        &router,
        "GET",
        &format!("{endpoints_path}?resource_kind=server&resource_id={paid_server}"),
        None,
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed["webhook_endpoints"].as_array().map(Vec::len),
        Some(3)
    );
    assert!(
        !listed.to_string().contains("discord-token")
            && !listed.to_string().contains("slack-token"),
        "a chat address's token is never served: {listed}",
    );

    // ------------------------------------------------------------------
    // The gate refuses a server without the add-on, with its reason.
    // ------------------------------------------------------------------
    let (status, _headers, refused) = send(
        &router,
        "POST",
        &endpoints_path,
        Some(&json!({
            "url": format!("{receivers}/unpaid/hooks"),
            "event_types": ["server.started"],
            "resource_kind": "server",
            "resource_id": unpaid_server,
        })),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{refused}");
    assert_eq!(refused["message"], ADD_ON_REFUSAL);
    assert_eq!(refused["code"], webhooks::ENDPOINT_REFUSED);

    // The library refuses it the same way, so an application's own route
    // cannot skip the gate the Developers routes pass.
    let endpoints = Endpoints::new(pool.clone(), &config, options.clone());
    let unpaid_scope = Scope::resource(team_id, Resource::new("server", unpaid_server));
    let refused = endpoints
        .create(
            &unpaid_scope,
            serde_json::from_value(json!({
                "url": format!("{receivers}/unpaid/hooks"),
                "event_types": ["server.started"],
            }))
            .expect("the request parses"),
        )
        .await
        .expect_err("the gate refuses on every surface");
    assert_eq!(refused.status(), StatusCode::PAYMENT_REQUIRED);

    // Requests that name no record, or no real event, are refused where typed.
    for (request, why) in [
        (
            json!({
                "url": format!("{receivers}/x/y"),
                "event_types": ["server.started"],
                "resource_kind": "server",
            }),
            "a kind without an id",
        ),
        (
            json!({ "url": format!("{receivers}/x/y"), "event_types": ["server.exploded"] }),
            "an event nobody declared",
        ),
        (
            json!({
                "url": format!("{receivers}/x/y"),
                "event_types": ["server.started"],
                "format": "carrier_pigeon",
            }),
            "a format that does not exist",
        ),
    ] {
        let (status, _headers, body) = send(
            &router,
            "POST",
            &endpoints_path,
            Some(&request),
            Some(&admin),
        )
        .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
            "{why} must be refused: {status} {body}",
        );
    }

    // ------------------------------------------------------------------
    // Emitting. Each event reaches the endpoints it belongs to, and no others.
    // ------------------------------------------------------------------
    let paid_resource = Resource::new("server", paid_server);
    let other_resource = Resource::new("server", other_server);

    let notified = webhooks::emit_about(
        &mut connection,
        team_id,
        &paid_resource,
        "server.started",
        &json!({ "name": "Survival" }),
    )
    .await
    .expect("emitting must succeed");
    assert_eq!(
        notified, 4,
        "the paid server's three endpoints and the team's"
    );

    let notified = webhooks::emit_about(
        &mut connection,
        team_id,
        &other_resource,
        "server.started",
        &json!({ "name": "Creative" }),
    )
    .await
    .expect("emitting must succeed");
    assert_eq!(notified, 2, "the other server's endpoint and the team's");

    let notified = webhooks::emit(
        &mut connection,
        team_id,
        "server.started",
        &json!({ "name": "Nowhere" }),
    )
    .await
    .expect("emitting must succeed");
    assert_eq!(
        notified, 1,
        "an event about nothing reaches unfiltered endpoints only"
    );

    let notified = webhooks::emit_about(
        &mut connection,
        team_id,
        &paid_resource,
        "player.joined",
        &json!({ "player": "Steve <@everyone>", "online": 4 }),
    )
    .await
    .expect("emitting must succeed");
    assert_eq!(
        notified, 3,
        "only the paid server's endpoints subscribe to joins"
    );

    let deliverer = webhooks::Deliverer::with_options(pool.clone(), &config, &options);
    let worker = Worker::builder(pool.clone())
        .register(move |job: DeliverWebhook| {
            let deliverer = deliverer.clone();
            async move { deliverer.deliver(job).await }
        })
        .poll_interval(Duration::from_millis(25))
        .build();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(worker.run(async move {
        let _stopped = stopped.await;
    }));

    settle(&mut connection).await;

    // Signed JSON: the paid server's two events, verbatim, verifiable.
    let json_requests = taken_by(&log, "json");
    assert_eq!(json_requests.len(), 2, "{json_requests:?}");
    let mut json_events: Vec<&str> = json_requests
        .iter()
        .filter_map(|received| received.header(signature::EVENT_HEADER))
        .collect();
    json_events.sort_unstable();
    assert_eq!(json_events, ["player.joined", "server.started"]);
    for received in &json_requests {
        let timestamp: i64 = received
            .header(signature::TIMESTAMP_HEADER)
            .and_then(|value| value.parse().ok())
            .expect("a JSON delivery is timestamped");
        assert!(
            signature::verify(
                &signing_secret,
                timestamp,
                received
                    .header(signature::SIGNATURE_HEADER)
                    .unwrap_or_default(),
                &received.body,
                Utc::now().timestamp(),
            ),
            "a JSON delivery verifies against its secret: {received:?}",
        );
    }

    // Discord: an embed per event, unsigned, rendered from the declarations.
    let discord_requests = taken_by(&log, "discord");
    assert_eq!(discord_requests.len(), 2, "{discord_requests:?}");
    let discord_titles: HashSet<String> = discord_requests
        .iter()
        .map(|received| {
            let body = received.json();
            assert_eq!(body["allowed_mentions"]["parse"], json!([]), "{body}");
            assert!(body.get("content").is_none(), "{body}");
            assert!(
                received.header(signature::SIGNATURE_HEADER).is_none(),
                "a chat delivery is not signed",
            );
            body["embeds"][0]["title"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(
        discord_titles,
        HashSet::from(["Survival started".to_owned(), "Player joined".to_owned()]),
        "the declared renderer, and the label for an event without one",
    );
    let joined = discord_requests
        .iter()
        .map(Received::json)
        .find(|body| body["embeds"][0]["title"] == "Player joined")
        .expect("the join reached Discord");
    assert!(
        !joined.to_string().contains("<@everyone>"),
        "a player's name cannot mention anyone: {joined}",
    );

    // Slack: Block Kit per event, with the title as its fallback text.
    let slack_requests = taken_by(&log, "slack");
    assert_eq!(slack_requests.len(), 2, "{slack_requests:?}");
    let slack_texts: HashSet<String> = slack_requests
        .iter()
        .map(|received| {
            let body = received.json();
            assert!(body["blocks"].is_array(), "{body}");
            body["text"].as_str().unwrap_or_default().to_owned()
        })
        .collect();
    assert_eq!(
        slack_texts,
        HashSet::from(["Survival started".to_owned(), "Player joined".to_owned()]),
    );

    // The other server's endpoint heard only its own server; the team's heard
    // every start, whichever record it was about.
    let other_requests = taken_by(&log, "other");
    assert_eq!(other_requests.len(), 1, "{other_requests:?}");
    assert_eq!(other_requests[0].json(), json!({ "name": "Creative" }));
    let mut team_names: Vec<String> = taken_by(&log, "team")
        .iter()
        .map(|received| {
            received.json()["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    team_names.sort_unstable();
    assert_eq!(team_names, ["Creative", "Nowhere", "Survival"]);

    // ------------------------------------------------------------------
    // A test delivery goes through the same path and reads in the log.
    // ------------------------------------------------------------------
    let discord_id = endpoint_id(&discord);
    let (status, _headers, tested) = send(
        &router,
        "POST",
        &format!("{endpoints_path}/{discord_id}/test"),
        None,
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{tested}");
    assert_eq!(
        tested["webhook_delivery"]["event_type"],
        webhooks::TEST_EVENT
    );

    settle(&mut connection).await;
    let discord_requests = taken_by(&log, "discord");
    assert_eq!(discord_requests.len(), 3);
    assert_eq!(
        discord_requests[2].json()["embeds"][0]["title"],
        "Webhook test"
    );

    let (status, _headers, page) = send(
        &router,
        "GET",
        &format!("{endpoints_path}/{discord_id}/deliveries"),
        None,
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["pagination"]["total_items"], 3);
    assert_eq!(
        page["webhook_deliveries"][0]["event_type"],
        webhooks::TEST_EVENT
    );
    for delivery in page["webhook_deliveries"].as_array().into_iter().flatten() {
        assert_eq!(delivery["status"], "delivered", "{delivery}");
    }

    // Another team reaches none of it, and another record's scope neither.
    for (method, path) in [
        ("POST", format!("{endpoints_path}/{discord_id}/test")),
        ("GET", format!("{endpoints_path}/{discord_id}/deliveries")),
    ] {
        let (status, _headers, _body) = send(&router, method, &path, None, Some(&outsider)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    let other_scope = Scope::resource(team_id, other_resource.clone());
    let missing = endpoints
        .send_test(&other_scope, discord_id)
        .await
        .expect_err("another record's scope cannot reach this endpoint");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // ------------------------------------------------------------------
    // New events pass the gate again: a create-then-PATCH cannot get round it.
    // ------------------------------------------------------------------
    let other_id = endpoint_id(&other);
    let (status, _headers, refused) = send(
        &router,
        "PATCH",
        &format!("{endpoints_path}/{other_id}"),
        Some(&json!({ "event_types": ["server.started", "player.joined"] })),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{refused}");
    assert_eq!(refused["message"], PLAYER_EVENTS_REFUSAL);
    let (status, _headers, unchanged) = send(
        &router,
        "PATCH",
        &format!("{endpoints_path}/{other_id}"),
        Some(&json!({ "event_types": ["server.started"], "active": true })),
        Some(&admin),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the events it was admitted with stand: {unchanged}"
    );

    // ------------------------------------------------------------------
    // A form that sends the shown address back changes nothing, however a
    // browser spells it, and a placeholder never replaces the real address.
    // ------------------------------------------------------------------
    let encoded = shown.replace('…', "%E2%80%A6");
    for resubmitted in [shown.to_owned(), format!(" {shown} "), encoded] {
        let (status, _headers, patched) = send(
            &router,
            "PATCH",
            &format!("{endpoints_path}/{discord_id}"),
            Some(&json!({ "url": resubmitted, "description": "Server channel" })),
            Some(&admin),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{resubmitted:?}: {patched}");
        assert_eq!(patched["webhook_endpoint"]["url"], shown);
    }
    let (status, _headers, refused) = send(
        &router,
        "PATCH",
        &format!("{endpoints_path}/{discord_id}"),
        Some(&json!({ "url": format!("{receivers}/discord/api/webhooks/43/…") })),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    endpoints
        .send_test(&Scope::team(team_id), discord_id)
        .await
        .expect("the test is queued");
    settle(&mut connection).await;
    let discord_requests = taken_by(&log, "discord");
    assert_eq!(discord_requests.len(), 4);
    assert!(
        discord_requests
            .iter()
            .all(|received| received.path == "api/webhooks/42/discord-token"),
        "the endpoint still delivers to the address it was given: {discord_requests:?}",
    );

    // ------------------------------------------------------------------
    // A failure records what went wrong, never the address's token.
    // ------------------------------------------------------------------
    let unreachable = subscribe(
        &router,
        &admin,
        &endpoints_path,
        &json!({
            // Port 9 is discard, which nothing on loopback listens on.
            "url": "http://127.0.0.1:9/api/webhooks/7/unreachable-token",
            "event_types": ["server.started"],
            "format": "discord",
        }),
    )
    .await;
    let unreachable_id = endpoint_id(&unreachable);
    endpoints
        .send_test(&Scope::team(team_id), unreachable_id)
        .await
        .expect("the test is queued");
    settle(&mut connection).await;
    let failure: Option<String> = webhook_deliveries::table
        .filter(webhook_deliveries::webhook_endpoint_id.eq(unreachable_id))
        .select(webhook_deliveries::last_error)
        .first(&mut connection)
        .await
        .expect("the failed delivery is recorded");
    let failure = failure.expect("a failed attempt says why");
    assert!(
        !failure.contains("unreachable-token"),
        "the token leaked: {failure}"
    );
    assert!(
        failure.to_lowercase().contains("connect"),
        "the failure names its cause, not only that sending failed: {failure}",
    );

    stop.send(()).expect("the worker must still be listening");
    running.await.expect("the worker must shut down cleanly");

    // ------------------------------------------------------------------
    // Deleting the record forgets its endpoints, and only its endpoints.
    // ------------------------------------------------------------------
    let forgotten = webhooks::forget_resource(&mut connection, &paid_resource)
        .await
        .expect("forgetting must succeed");
    assert_eq!(forgotten, 3);
    let left = endpoints
        .list(&Scope::team(team_id))
        .await
        .expect("the team's endpoints list");
    let left: HashSet<Uuid> = left.iter().map(|endpoint| endpoint.id).collect();
    assert_eq!(
        left,
        HashSet::from([endpoint_id(&other), endpoint_id(&team_wide), unreachable_id]),
    );
}
