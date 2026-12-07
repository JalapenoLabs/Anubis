//! Staff channels: two destinations, each hearing only its own events, a burst folded, and the rest.
//!
//! An operator adds a Slack channel and a Discord channel through the
//! operator routes, each subscribed to different events. Real sign-ups, a
//! new organization, an error report, an application's own event, the
//! credentials store's news, and a release then reach exactly the channels
//! that chose them, a burst of sign-ups arriving as one message and then one
//! summary. A refused address pauses its channel and tells operators once, a
//! `429` is waited out, a test and the delivery log read back, and nothing a
//! message carries is unredacted.
//!
//! Slack and Discord are never called. Outside production a channel's address
//! may point anywhere, so both "services" here are one loopback server that
//! records every body it is sent, answers as the service would, and can be
//! told to refuse or rate limit. The fold window is a minute; rather than
//! wait one, the test moves the rows' send times back, which is the only
//! clock the fold reads.
//!
//! Each narrative takes a database of its own, because a worker claims every
//! delivery job in its database. Requires `DATABASE_URL`; without it the
//! tests log a skip and pass.

mod support;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anubis::auth::secret_box::SecretKey;
use anubis::chat::{ChatMessage, Tone};
use anubis::config::AppConfig;
use anubis::credentials::{Catalog, Credentials, Definition};
use anubis::jobs::Worker;
use anubis::reporting::{
    self, FileErrorReport, FiledIssue, Filer, NewIssue, Report, Source, Tracker, TrackerFuture,
};
use anubis::roles::RoleSet;
use anubis::schema::staff_channels as channel_rows;
use anubis::schema::{
    audit_events, credentials, error_reports, jobs, notifications, staff_channel_deliveries, users,
};
use anubis::staff_channels::{self, CredentialRelay, DeliverStaffChannel, Events, StaffChannels};
use anubis::webhooks::EventType;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use chrono::{TimeDelta, Utc};
use diesel::dsl::IntervalDsl;
use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde_json::{Value, json};
use support::{Harness, TestDatabase, register, send};
use uuid::Uuid;

/// Operators manage credentials and staff channels; support may do neither.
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
    models:
      Team: [manage]
  operator:
    scopes: [platform]
    models:
      Platform::Credential: [manage]
      Platform::StaffChannel: [manage]
  support:
    scopes: [platform]
    models:
      Ledger: [read]
";

/// The application's own event, declared for the staff channels.
const SERVER_CREATED: &str = "server.created";

/// An event whose renderer panics, as an application's bug would.
const SERVER_BROKEN: &str = "server.broken";

/// A credential the application declares, whose changes the channels hear.
const OVH_SECRET: &str = "OVH_APPLICATION_SECRET";

/// How long a step may take to reach the fake services.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(20);

fn unlock<Guarded>(guarded: &Mutex<Guarded>) -> MutexGuard<'_, Guarded> {
    guarded.lock().expect("the test lock must not be poisoned")
}

/// One post the fake services took.
#[derive(Debug, Clone)]
struct Posted {
    /// The first path segment, which names the channel in these tests.
    receiver: String,
    /// The rest of the path, the token among it.
    rest: String,
    body: Value,
}

/// An answer a receiver gives once, before it goes back to accepting.
#[derive(Debug, Clone)]
struct Scripted {
    status: StatusCode,
    headers: Vec<(&'static str, &'static str)>,
    body: &'static str,
}

#[derive(Debug, Default)]
struct Services {
    posted: Vec<Posted>,
    scripted: HashMap<String, VecDeque<Scripted>>,
}

/// One loopback server standing in for Slack and Discord.
#[derive(Debug, Clone)]
struct FakeServices {
    base: String,
    state: Arc<Mutex<Services>>,
}

impl FakeServices {
    async fn start() -> Self {
        let state: Arc<Mutex<Services>> = Arc::default();
        let router = Router::new()
            .route("/{receiver}/{*rest}", post(take))
            .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the fake services must bind a loopback port");
        let address = listener
            .local_addr()
            .expect("the fake services have an address");
        tokio::spawn(async move {
            let _served = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{address}"),
            state,
        }
    }

    /// A Slack-shaped address whose posts are recorded under `receiver`.
    fn slack(&self, receiver: &str) -> String {
        format!(
            "{}/{receiver}/T000/B000/slacktoken{}",
            self.base,
            Uuid::new_v4().simple()
        )
    }

    /// A Discord-shaped address whose posts are recorded under `receiver`.
    fn discord(&self, receiver: &str) -> String {
        format!(
            "{}/{receiver}/1234/discordtoken{}",
            self.base,
            Uuid::new_v4().simple()
        )
    }

    /// Makes `receiver` answer `answer` once, before it accepts again.
    fn script(&self, receiver: &str, answer: Scripted) {
        unlock(&self.state)
            .scripted
            .entry(receiver.to_owned())
            .or_default()
            .push_back(answer);
    }

    /// What `receiver` was sent and accepted, oldest first.
    fn taken_by(&self, receiver: &str) -> Vec<Value> {
        unlock(&self.state)
            .posted
            .iter()
            .filter(|posted| posted.receiver == receiver)
            .map(|posted| posted.body.clone())
            .collect()
    }

    /// The paths `receiver` was posted at, after its name, oldest first.
    fn paths_taken_by(&self, receiver: &str) -> Vec<String> {
        unlock(&self.state)
            .posted
            .iter()
            .filter(|posted| posted.receiver == receiver)
            .map(|posted| posted.rest.clone())
            .collect()
    }

    /// Waits until `receiver` has been sent `count` posts, answering them.
    async fn await_posts(&self, receiver: &str, count: usize) -> Vec<Value> {
        let waited = tokio::time::timeout(SETTLE_TIMEOUT, async {
            loop {
                let taken = self.taken_by(receiver);
                if taken.len() >= count {
                    return taken;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        waited.unwrap_or_else(|_elapsed| {
            panic!(
                "{receiver} was sent {:?}, not {count} posts",
                self.taken_by(receiver)
            )
        })
    }
}

/// Records a post and answers it the way its receiver was scripted to, or accepts it.
async fn take(
    State(state): State<Arc<Mutex<Services>>>,
    Path((receiver, rest)): Path<(String, String)>,
    body: String,
) -> impl IntoResponse {
    let mut state = unlock(&state);
    let body: Value = serde_json::from_str(&body).expect("every post is JSON");
    state.posted.push(Posted {
        receiver: receiver.clone(),
        rest,
        body,
    });
    let scripted = state
        .scripted
        .get_mut(&receiver)
        .and_then(VecDeque::pop_front);
    match scripted {
        Some(answer) => {
            let mut headers = HeaderMap::new();
            for (name, value) in answer.headers {
                headers.insert(name, HeaderValue::from_static(value));
            }
            (answer.status, headers, answer.body).into_response()
        }
        // Slack answers `200 ok`, Discord `204`; either is acceptance.
        None => (StatusCode::OK, "ok").into_response(),
    }
}

/// The title a post carries, as a person reads it in the channel.
///
/// Slack's is its notification text; Discord's is the embed's title, whose
/// markdown punctuation arrives backslash-escaped and reads as itself.
fn title(body: &Value) -> String {
    if let Some(text) = body["text"].as_str() {
        return text.to_owned();
    }
    body["embeds"][0]["title"]
        .as_str()
        .expect("a Discord post carries one embed with a title")
        .replace('\\', "")
}

/// Every piece of text a post carries, for asserting what it does not.
fn text_of(body: &Value) -> String {
    body.to_string()
}

/// Everything one narrative's deployment holds: its routes, its store, its channels.
struct Deployment {
    harness: Harness,
    operator_routes: Router,
    credentials: Credentials,
    staff_channels: StaffChannels,
    services: FakeServices,
}

impl Deployment {
    async fn boot(database: &TestDatabase) -> Self {
        let harness = Harness::boot(database).await;
        let services = FakeServices::start().await;
        let config = config();
        let roles = RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
        let credentials = Credentials::builder(harness.pool.clone(), &config, &roles)
            .catalog(Catalog::framework().define(Definition::secret(
                OVH_SECRET,
                "OVH",
                "Application secret",
            )))
            .relay(CredentialRelay)
            .seed_from(|_name| None)
            .start()
            .await
            .expect("the store must open");
        let staff_channels =
            StaffChannels::builder(harness.pool.clone(), &config, &credentials, &roles)
                .events(events())
                .build();
        let operator_routes = Router::new()
            .nest(
                "/platform",
                anubis::credentials::router(credentials.clone()),
            )
            .nest("/platform", staff_channels::router(staff_channels.clone()))
            .layer(anubis::guard::layer(harness.pool.clone(), roles));

        Self {
            harness,
            operator_routes,
            credentials,
            staff_channels,
            services,
        }
    }

    /// A worker running the staff channel deliveries (and filings) of this deployment.
    fn worker(&self, tracker: Option<Arc<dyn Tracker>>) -> tokio::sync::oneshot::Sender<()> {
        let staff_channels = self.staff_channels.clone();
        let mut builder = Worker::builder(self.harness.pool.clone())
            .poll_interval(Duration::from_millis(25))
            .register(move |job: DeliverStaffChannel| {
                let staff_channels = staff_channels.clone();
                async move { staff_channels.deliver(job).await }
            });
        if let Some(tracker) = tracker {
            let filer = Filer::new(self.harness.pool.clone(), tracker, "Staff channels test");
            builder = builder.register(move |job: FileErrorReport| {
                let filer = filer.clone();
                async move { filer.file(job).await }
            });
        }
        let worker = builder.build();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(worker.run(async move {
            let _stopped = stopped.await;
        }));
        stop
    }

    /// Registers an operator holding `platform_role`, answering their session and id.
    async fn operator(&self, platform_role: &str) -> (String, Uuid) {
        let email = format!("{platform_role}-{}@example.com", Uuid::new_v4());
        let cookie = register(&self.harness.router, &email).await;
        let mut connection = self.connection().await;
        let id = diesel::update(users::table.filter(users::email.eq(&email)))
            .set(users::platform_roles.eq(vec![platform_role.to_owned()]))
            .returning(users::id)
            .get_result(&mut connection)
            .await
            .expect("the role must be granted");
        (cookie, id)
    }

    /// Adds a channel through the operator routes, answering it as the route did.
    async fn add_channel(&self, cookie: &str, body: &Value) -> Value {
        let (status, _headers, created) = send(
            &self.operator_routes,
            "POST",
            "/platform/staff-channels",
            Some(body),
            Some(cookie),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "body: {created}");
        created["staff_channel"].clone()
    }

    async fn connection(
        &self,
    ) -> diesel_async::pooled_connection::deadpool::Object<AsyncPgConnection> {
        self.harness.pool.get().await.expect("a connection")
    }

    /// Emits `event_type` in a transaction of its own, as an application's write would.
    async fn emit(&self, event_type: &str, payload: Value) -> usize {
        let mut connection = self.connection().await;
        connection
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                staff_channels::emit(transaction, event_type, &payload).await
            })
            .await
            .expect("the event must be emitted")
    }

    /// Lets a minute pass for the fold: moves every delivery's clock back and runs what waited.
    ///
    /// When each event arrived and when each was sent are the only clocks the
    /// fold reads, so moving both back a minute is the minute passing.
    async fn a_minute_passes(&self) {
        let mut connection = self.connection().await;
        diesel::update(staff_channel_deliveries::table)
            .set((
                staff_channel_deliveries::created_at
                    .eq(staff_channel_deliveries::created_at - 61.seconds()),
                staff_channel_deliveries::sent_at
                    .eq(staff_channel_deliveries::sent_at - 61.seconds()),
            ))
            .execute(&mut connection)
            .await
            .expect("the clocks must move");
        diesel::update(channel_rows::table)
            .set(channel_rows::next_send_at.eq(None::<chrono::DateTime<Utc>>))
            .execute(&mut connection)
            .await
            .expect("pacing must clear");
        diesel::update(jobs::table.filter(jobs::kind.eq("anubis.staff_channels.deliver")))
            .set(jobs::run_at.eq(diesel::dsl::now))
            .execute(&mut connection)
            .await
            .expect("waiting runs must come due");
    }

    /// Waits until `channel_id`'s next run is queued for later, as a held burst's is.
    async fn await_run_waiting(&self, channel_id: Uuid) {
        let waited = tokio::time::timeout(SETTLE_TIMEOUT, async {
            loop {
                let mut connection = self.connection().await;
                let due: Option<chrono::DateTime<Utc>> = channel_rows::table
                    .find(channel_id)
                    .select(channel_rows::run_due_at)
                    .first(&mut connection)
                    .await
                    .expect("the channel must read");
                if due.is_some_and(|due| due > Utc::now() + TimeDelta::seconds(30)) {
                    return;
                }
                drop(connection);
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "the held burst never queued its run for later"
        );
    }

    /// Waits until `channel_id`'s statuses satisfy `settled`, answering them.
    ///
    /// A service takes a post before the worker writes down how it went, so
    /// what a receiver saw is ahead of the rows for a moment.
    async fn await_statuses(
        &self,
        channel_id: Uuid,
        settled: impl Fn(&[(String, String)]) -> bool,
    ) -> Vec<(String, String)> {
        let waited = tokio::time::timeout(SETTLE_TIMEOUT, async {
            loop {
                let statuses = self.statuses(channel_id).await;
                if settled(&statuses) {
                    return statuses;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        if let Ok(statuses) = waited {
            return statuses;
        }
        let statuses = self.statuses(channel_id).await;
        panic!("the deliveries never settled: {statuses:?}");
    }

    /// The statuses of every delivery to `channel_id`, by event, oldest first.
    async fn statuses(&self, channel_id: Uuid) -> Vec<(String, String)> {
        let mut connection = self.connection().await;
        staff_channel_deliveries::table
            .filter(staff_channel_deliveries::staff_channel_id.eq(channel_id))
            .order(staff_channel_deliveries::created_at.asc())
            .select((
                staff_channel_deliveries::event_type,
                staff_channel_deliveries::status,
            ))
            .load(&mut connection)
            .await
            .expect("deliveries must read")
    }
}

fn config() -> AppConfig {
    let key = SecretKey::generate().to_base64();
    AppConfig::from_lookup(move |name| match name {
        "ANUBIS_ENV" => Some("test".to_owned()),
        "APP_URL" => Some("https://app.example.com".to_owned()),
        "RATE_LIMIT_DISABLED" => Some("true".to_owned()),
        "ANUBIS_SECRET_KEY" => Some(key.clone()),
        _other => None,
    })
    .expect("the test config must parse")
}

/// The framework's events and the application's own, whose renderer quotes what it is handed.
fn events() -> Events {
    Events::framework()
        .declare(
            EventType::new(
                SERVER_BROKEN,
                "Server broken",
                "A renderer with a bug in it.",
            )
            .render(|_payload| panic!("a renderer with a bug in it")),
        )
        .declare(
            EventType::new(
                SERVER_CREATED,
                "Server created",
                "A customer ordered a server.",
            )
            .render(|payload| {
                let name = payload["name"].as_str().unwrap_or("A server");
                let note = payload["note"].as_str().unwrap_or_default();
                ChatMessage::new(format!("{name} was ordered"))
                    .body(note)
                    .field("Ordered by", payload["by"].as_str().unwrap_or_default())
                    .field("Key", payload["api_key"].as_str().unwrap_or_default())
                    .tone(Tone::Success)
            }),
        )
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: two channels, every framework event, and a burst, end to end"
)]
async fn two_channels_each_hear_only_their_own_events_and_a_burst_arrives_as_one_summary() {
    let Some(database) = TestDatabase::create("staff_channels_two").await else {
        return;
    };
    let deployment = Deployment::boot(&database).await;
    let (cookie, _operator_id) = deployment.operator("operator").await;
    let tracker = Arc::new(RecordingTracker::default());
    let _worker = deployment.worker(Some(Arc::clone(&tracker) as Arc<dyn Tracker>));
    // A second worker on the same queue, as a second process would be: the
    // channel still posts one message at a time and folds a burst once.
    let _second_worker = deployment.worker(None);

    let critical_address = deployment.services.slack("critical");
    let critical = deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "Critical",
                "kind": "slack",
                "address": critical_address,
                "event_types": [
                    staff_channels::ERROR_REPORT_FILED,
                    staff_channels::CREDENTIAL_CHANGED,
                    SERVER_CREATED,
                ],
            }),
        )
        .await;
    let growth = deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "Growth",
                "kind": "discord",
                "address": deployment.services.discord("growth"),
                "event_types": [
                    staff_channels::ACCOUNT_SIGNED_UP,
                    staff_channels::ORGANIZATION_CREATED,
                    staff_channels::RELEASE_LIVE,
                ],
            }),
        )
        .await;

    let growth_id: Uuid = growth["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("an id");

    // The address is shown with its token hidden, and sealed in the store.
    let shown = critical["address"].as_str().expect("an address");
    assert!(shown.ends_with("/critical/T000/B000/…"), "{shown}");
    let channel_id: Uuid = critical["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("an id");
    let mut connection = deployment.connection().await;
    let sealed: Option<String> = credentials::table
        .filter(credentials::name.eq(staff_channels::credential_name(channel_id)))
        .select(credentials::sealed_value)
        .first(&mut connection)
        .await
        .expect("the address is a credential");
    let sealed = sealed.expect("sealed, never in the clear");
    assert!(!sealed.contains("slacktoken"), "the token must be sealed");
    drop(connection);

    // A burst of sign-ups: the first goes at once, the rest wait for the minute.
    for _signup in 0..4 {
        register(
            &deployment.harness.router,
            &format!("customer-{}@example.org", Uuid::new_v4()),
        )
        .await;
    }
    let first = deployment.services.await_posts("growth", 1).await;
    assert_eq!(title(&first[0]), "New sign-up");
    assert_eq!(
        first[0]["embeds"][0]["fields"][0]["value"], "example.org",
        "the domain, never the address: {}",
        first[0]
    );
    // An organization someone creates is news on its own, beside the burst:
    // it goes at once, though the channel's next run waits out the burst's
    // minute (regression: a new event was left to that run and waited too).
    deployment.await_run_waiting(growth_id).await;
    let mut connection = deployment.connection().await;
    let queued_for_later: i64 = jobs::table
        .filter(jobs::kind.eq("anubis.staff_channels.deliver"))
        .filter(jobs::run_at.gt(Utc::now() + TimeDelta::seconds(30)))
        .count()
        .get_result(&mut connection)
        .await
        .expect("the queue must read");
    assert_eq!(
        queued_for_later, 1,
        "the burst's nudges queue one run between them"
    );
    drop(connection);
    let (status, _headers, body) = send(
        &deployment.harness.router,
        "POST",
        "/tenancy/organizations",
        Some(&json!({ "name": "Acme Servers" })),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let growth_posts = deployment.services.await_posts("growth", 2).await;
    assert_eq!(title(&growth_posts[1]), "New organization: Acme Servers");

    deployment.a_minute_passes().await;
    let growth_posts = deployment.services.await_posts("growth", 3).await;
    assert_eq!(
        title(&growth_posts[2]),
        "Sign-up: 3 more in the last minute",
        "the rest of the burst is one summary: {growth_posts:?}",
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        deployment.services.taken_by("growth").len(),
        3,
        "two workers never post a burst twice",
    );
    let statuses = deployment
        .await_statuses(growth_id, |statuses| {
            statuses.iter().all(|(_event, status)| status != "pending")
        })
        .await;
    let folded = statuses
        .iter()
        .filter(|(_event, status)| status == "folded")
        .count();
    assert_eq!(folded, 3, "{statuses:?}");

    // An error report filed as an issue reaches the critical channel alone.
    let mut connection = deployment.connection().await;
    reporting::record(
        &mut connection,
        &Report::new(
            Source::Server,
            "db.query.failed",
            "the database refused a query",
        ),
    )
    .await
    .expect("the fault must be recorded");
    drop(connection);
    let critical_posts = deployment.services.await_posts("critical", 1).await;
    assert_eq!(
        title(&critical_posts[0]),
        "New error: [server] the database refused a query"
    );
    assert!(
        text_of(&critical_posts[0]).contains("https://github.com/o/r/issues/101"),
        "it links to the issue: {}",
        critical_posts[0],
    );

    // The application's own event, its renderer handed a secret and an
    // address, reaches the critical channel with neither.
    let reached = deployment
        .emit(
            SERVER_CREATED,
            json!({
                "name": "Survival",
                "note": "provisioned with token=hunter2hunter2",
                "by": "ada@example.com",
                "api_key": "plainkeyvalue",
            }),
        )
        .await;
    assert_eq!(reached, 1, "only the critical channel subscribes to it");
    let critical_posts = deployment.services.await_posts("critical", 2).await;
    assert_eq!(title(&critical_posts[1]), "Survival was ordered");
    for secret in ["hunter2hunter2", "ada@example.com", "plainkeyvalue"] {
        assert!(
            !text_of(&critical_posts[1]).contains(secret),
            "{secret} leaked: {}",
            critical_posts[1],
        );
    }

    // The credentials store's news: a declared credential's change is posted,
    // and a channel's own address, which nobody declared, is not.
    let mut connection = deployment.connection().await;
    deployment
        .credentials
        .set(
            &mut connection,
            &anubis::audit::Context::system(),
            OVH_SECRET,
            "ovh-secret-generated-for-this-test",
            None,
        )
        .await
        .expect("the credential must be stored");
    drop(connection);
    let critical_posts = deployment.services.await_posts("critical", 3).await;
    assert_eq!(
        title(&critical_posts[2]),
        "OVH Application secret was stored"
    );
    assert!(
        !text_of(&critical_posts[2]).contains("ovh-secret-generated"),
        "no event carries a value: {}",
        critical_posts[2],
    );
    let critical_statuses = deployment.statuses(channel_id).await;
    let credential_news = critical_statuses
        .iter()
        .filter(|(event, _status)| event == staff_channels::CREDENTIAL_CHANGED)
        .count();
    assert_eq!(
        credential_news, 1,
        "sealing the two channels' addresses is never relayed: {critical_statuses:?}",
    );

    // A release is announced once, however many processes boot with it.
    let mut first_boot = deployment.connection().await;
    let mut second_boot = deployment.connection().await;
    let (first_announced, second_announced) = tokio::join!(
        staff_channels::announce_release(&mut first_boot, "1.4.0"),
        staff_channels::announce_release(&mut second_boot, "1.4.0"),
    );
    let announced = [
        first_announced.expect("the release must be recorded"),
        second_announced.expect("the release must be recorded"),
    ];
    assert_eq!(
        announced.iter().filter(|announced| **announced).count(),
        1,
        "two instances booting together announce it once",
    );
    drop((first_boot, second_boot));
    let mut connection = deployment.connection().await;
    let restarted = staff_channels::announce_release(&mut connection, "1.4.0")
        .await
        .expect("the release must be recorded");
    assert!(
        !restarted,
        "an instance restarting on a version already live says nothing"
    );
    staff_channels::announce_release(&mut connection, "1.5.0")
        .await
        .expect("the release must be recorded");
    drop(connection);

    // 1.4.0 goes at once; 1.5.0, a moment later, waits out the minute alone.
    deployment.services.await_posts("growth", 4).await;
    deployment.a_minute_passes().await;
    let growth_posts = deployment.services.await_posts("growth", 5).await;
    let releases: Vec<String> = growth_posts.iter().skip(3).map(title).collect();
    assert_eq!(
        releases,
        ["Release 1.4.0 is live", "Release 1.5.0 is live"],
        "two releases a minute apart read as two messages: {growth_posts:?}",
    );
    assert_eq!(growth_posts[4]["embeds"][0]["fields"][0]["value"], "1.4.0");

    // Neither channel heard the other's events.
    assert!(
        deployment
            .services
            .taken_by("critical")
            .iter()
            .all(|post| !title(post).contains("sign-up") && !title(post).contains("Release")),
    );
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: a rate limit waited out, a refusal, the pause, and the resume"
)]
async fn a_refused_address_pauses_its_channel_and_tells_operators_once() {
    let Some(database) = TestDatabase::create("staff_channels_refused").await else {
        return;
    };
    let deployment = Deployment::boot(&database).await;
    let (cookie, operator_id) = deployment.operator("operator").await;
    let _worker = deployment.worker(None);

    let created = deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "Archived",
                "kind": "slack",
                "address": deployment.services.slack("archived"),
                "event_types": [SERVER_CREATED],
            }),
        )
        .await;
    let channel_id = created["id"].as_str().expect("an id").to_owned();

    // Slack has rate limited the channel once; the post waits it out.
    deployment.services.script(
        "archived",
        Scripted {
            status: StatusCode::TOO_MANY_REQUESTS,
            headers: vec![("retry-after", "1")],
            body: "rate_limited",
        },
    );
    deployment
        .emit(SERVER_CREATED, json!({ "name": "First" }))
        .await;
    let posts = deployment.services.await_posts("archived", 2).await;
    assert_eq!(
        title(&posts[1]),
        "First was ordered",
        "retried once the wait passed"
    );
    let channel: Uuid = channel_id.parse().expect("a uuid");
    deployment
        .await_statuses(channel, |statuses| {
            statuses == [(SERVER_CREATED.to_owned(), "sent".to_owned())]
        })
        .await;

    // Then Slack says the channel is archived: the channel pauses.
    deployment.services.script(
        "archived",
        Scripted {
            status: StatusCode::GONE,
            headers: Vec::new(),
            body: "channel_is_archived",
        },
    );
    deployment
        .emit(SERVER_CREATED, json!({ "name": "Second" }))
        .await;
    // A second of the same kind within the minute waits for the minute.
    deployment.a_minute_passes().await;
    deployment.services.await_posts("archived", 3).await;
    let paused = tokio::time::timeout(SETTLE_TIMEOUT, async {
        loop {
            let (_status, _headers, body) = send(
                &deployment.operator_routes,
                "GET",
                &format!("/platform/staff-channels/{channel_id}"),
                None,
                Some(&cookie),
            )
            .await;
            if body["staff_channel"]["active"] == false {
                return body["staff_channel"].clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the channel must pause");
    assert!(
        paused["pause_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("channel_is_archived")),
        "{paused}",
    );

    // A paused channel receives nothing new.
    let reached = deployment
        .emit(SERVER_CREATED, json!({ "name": "Third" }))
        .await;
    assert_eq!(reached, 0);

    let mut connection = deployment.connection().await;
    let notices: Vec<(String, String, Option<String>)> = notifications::table
        .filter(notifications::user_id.eq(operator_id))
        .select((
            notifications::kind,
            notifications::title,
            notifications::href,
        ))
        .load(&mut connection)
        .await
        .expect("notifications must read");
    assert_eq!(
        notices,
        [(
            "staff_channel.paused".to_owned(),
            "The staff channel Archived was paused".to_owned(),
            Some(staff_channels::DEFAULT_NOTIFICATION_HREF.to_owned()),
        )],
        "one notice, naming the channel, linking to its screen",
    );
    let paused_by_system: Vec<Option<Uuid>> = audit_events::table
        .filter(audit_events::action.eq("staff_channel.paused"))
        .select(audit_events::user_id)
        .load(&mut connection)
        .await
        .expect("the audit log must read");
    assert_eq!(paused_by_system, [None]);
    drop(connection);
    // Recorded once the pause has committed, as bookkeeping after it.
    let recorded = tokio::time::timeout(SETTLE_TIMEOUT, async {
        loop {
            let mut connection = deployment.connection().await;
            let refusal: Option<String> = credentials::table
                .filter(credentials::name.eq(staff_channels::credential_name(channel)))
                .select(credentials::refusal)
                .first(&mut connection)
                .await
                .expect("the address is a credential");
            if refusal.is_some_and(|refusal| refusal.contains("410")) {
                return;
            }
            drop(connection);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        recorded.is_ok(),
        "the refusal is recorded against the address"
    );

    // Resuming clears the reason, and a test goes out again.
    let (status, _headers, body) = send(
        &deployment.operator_routes,
        "PATCH",
        &format!("/platform/staff-channels/{channel_id}"),
        Some(&json!({ "active": true, "address": paused["address"] })),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["staff_channel"]["active"], true);
    assert_eq!(body["staff_channel"]["pause_reason"], Value::Null);
    assert_eq!(
        body["staff_channel"]["address"], paused["address"],
        "the shown address sent back keeps the one it has",
    );

    // A new token for the same channel shows the same, and still replaces the
    // address (regression: it was taken for the shown one and dropped).
    let replacement = format!(
        "{}/archived/T000/B000/replacementtoken",
        deployment.services.base
    );
    let (status, _headers, body) = send(
        &deployment.operator_routes,
        "PATCH",
        &format!("/platform/staff-channels/{channel_id}"),
        Some(&json!({ "address": replacement })),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["staff_channel"]["address"], paused["address"]);
    let (status, _headers, _body) = send(
        &deployment.operator_routes,
        "POST",
        &format!("/platform/staff-channels/{channel_id}/test"),
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    deployment.services.await_posts("archived", 4).await;
    let paths = deployment.services.paths_taken_by("archived");
    assert_eq!(
        paths.last().map(String::as_str),
        Some("T000/B000/replacementtoken"),
        "the test goes to the new address: {paths:?}",
    );
    let mut connection = deployment.connection().await;
    let replaced: i64 = audit_events::table
        .filter(audit_events::action.eq("staff_channel.updated"))
        .filter(audit_events::changes.has_key("address"))
        .count()
        .get_result(&mut connection)
        .await
        .expect("the audit log must read");
    assert_eq!(replaced, 1, "the replacement is audited");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_fails_part_way_is_resumed_by_its_own_retry() {
    let Some(database) = TestDatabase::create("staff_channels_resumed").await else {
        return;
    };
    let deployment = Deployment::boot(&database).await;
    let (cookie, _operator_id) = deployment.operator("operator").await;
    let _worker = deployment.worker(None);
    let created = deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "Releases",
                "kind": "discord",
                "address": deployment.services.discord("releases"),
                "event_types": [staff_channels::RELEASE_LIVE],
            }),
        )
        .await;
    let channel_id: Uuid = created["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("an id");

    // The post goes out, and writing down how it went fails once, as a
    // database blip would; nothing else ever nudges this channel again.
    let mut connection = deployment.connection().await;
    diesel::sql_query(
        "ALTER TABLE staff_channel_deliveries ADD CONSTRAINT blip \
         CHECK (status NOT IN ('sent', 'folded')) NOT VALID",
    )
    .execute(&mut connection)
    .await
    .expect("the blip must be armed");
    drop(connection);
    let mut boot = deployment.connection().await;
    staff_channels::announce_release(&mut boot, "2.0.0")
        .await
        .expect("the release must be recorded");
    drop(boot);
    deployment.services.await_posts("releases", 1).await;
    // Cleared only once the run has failed for it, so the failure is certain.
    let failed = tokio::time::timeout(SETTLE_TIMEOUT, async {
        loop {
            let mut connection = deployment.connection().await;
            let failures: i64 = jobs::table
                .filter(jobs::kind.eq("anubis.staff_channels.deliver"))
                .filter(jobs::last_error.is_not_null())
                .count()
                .get_result(&mut connection)
                .await
                .expect("the queue must read");
            if failures > 0 {
                return;
            }
            drop(connection);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(failed.is_ok(), "the run never failed recording its post");
    let mut connection = deployment.connection().await;
    diesel::sql_query("ALTER TABLE staff_channel_deliveries DROP CONSTRAINT blip")
        .execute(&mut connection)
        .await
        .expect("the blip must clear");
    drop(connection);

    // The run's retry resumes it: the delivery is sent, at least once.
    let sent = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let statuses = deployment.statuses(channel_id).await;
            if statuses == [(staff_channels::RELEASE_LIVE.to_owned(), "sent".to_owned())] {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert!(
        sent.is_ok(),
        "the run was never resumed: {:?}",
        deployment.statuses(channel_id).await
    );
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: the operator surface from an empty list to a removed channel"
)]
async fn a_test_message_reads_back_in_the_delivery_log_for_operators_alone() {
    let Some(database) = TestDatabase::create("staff_channels_test").await else {
        return;
    };
    let deployment = Deployment::boot(&database).await;
    let (cookie, _operator_id) = deployment.operator("operator").await;
    let (support_cookie, _support_id) = deployment.operator("support").await;
    let stranger = register(
        &deployment.harness.router,
        &format!("stranger-{}@example.com", Uuid::new_v4()),
    )
    .await;
    let _worker = deployment.worker(None);

    // Nothing is preset: no channel exists until an operator adds one.
    let (status, _headers, body) = send(
        &deployment.operator_routes,
        "GET",
        "/platform/staff-channels",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["staff_channels"], json!([]));

    // The events a channel may choose from, the application's among them.
    let (status, _headers, body) = send(
        &deployment.operator_routes,
        "GET",
        "/platform/staff-channel-events",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let listed: Vec<&str> = body["events"]
        .as_array()
        .expect("a list")
        .iter()
        .filter_map(|event| event["event_type"].as_str())
        .collect();
    assert!(
        listed.contains(&staff_channels::ACCOUNT_SIGNED_UP),
        "{listed:?}"
    );
    assert!(listed.contains(&SERVER_CREATED), "{listed:?}");

    // Bad input is refused with the rule it broke.
    for (body, expected) in [
        (
            json!({ "name": "x", "kind": "slack", "address": "ftp://example.com/a", "event_types": [] }),
            "https",
        ),
        (
            json!({
                "name": "x",
                "kind": "slack",
                "address": deployment.services.slack("x"),
                "event_types": ["project.created"],
            }),
            "project.created",
        ),
        (
            json!({ "name": "  ", "kind": "slack", "address": deployment.services.slack("x") }),
            "Name the channel",
        ),
    ] {
        let (status, _headers, answer) = send(
            &deployment.operator_routes,
            "POST",
            "/platform/staff-channels",
            Some(&body),
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {answer}");
        assert!(
            answer["message"]
                .as_str()
                .is_some_and(|message| message.contains(expected)),
            "{answer} must name {expected}",
        );
    }

    let created = deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "General",
                "kind": "discord",
                "address": deployment.services.discord("general"),
            }),
        )
        .await;
    assert_eq!(
        created["event_types"],
        json!([]),
        "a channel starts from none"
    );
    let channel_id = created["id"].as_str().expect("an id").to_owned();

    let (status, _headers, body) = send(
        &deployment.operator_routes,
        "POST",
        &format!("/platform/staff-channels/{channel_id}/test"),
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let posts = deployment.services.await_posts("general", 1).await;
    assert_eq!(title(&posts[0]), "Staff channel test");
    assert_eq!(posts[0]["allowed_mentions"], json!({ "parse": [] }));

    let log = tokio::time::timeout(SETTLE_TIMEOUT, async {
        loop {
            let (_status, _headers, body) = send(
                &deployment.operator_routes,
                "GET",
                &format!("/platform/staff-channels/{channel_id}/deliveries"),
                None,
                Some(&cookie),
            )
            .await;
            if body["deliveries"][0]["status"] == "sent" {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the test must read as sent");
    assert_eq!(log["deliveries"][0]["title"], "Staff channel test");
    assert_eq!(log["deliveries"][0]["label"], "Test message");
    assert_eq!(log["pagination"]["total_items"], 1);

    // The surface is the platform tier's: a stranger reads it as nothing, and
    // an operator without the grant is refused.
    for (session, expected) in [
        (&stranger, StatusCode::NOT_FOUND),
        (&support_cookie, StatusCode::FORBIDDEN),
    ] {
        let (status, _headers, _body) = send(
            &deployment.operator_routes,
            "GET",
            "/platform/staff-channels",
            None,
            Some(session),
        )
        .await;
        assert_eq!(status, expected);
    }

    // Removing the channel clears its sealed address and takes its log.
    let (status, _headers, body) = send(
        &deployment.operator_routes,
        "DELETE",
        &format!("/platform/staff-channels/{channel_id}"),
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {body}");
    let channel: Uuid = channel_id.parse().expect("a uuid");
    assert!(deployment.statuses(channel).await.is_empty());
    let mut connection = deployment.connection().await;
    let sealed: Option<String> = credentials::table
        .filter(credentials::name.eq(staff_channels::credential_name(channel)))
        .select(credentials::sealed_value)
        .first(&mut connection)
        .await
        .expect("a cleared credential keeps its row");
    assert_eq!(sealed, None);
    let actions: Vec<String> = audit_events::table
        .filter(audit_events::subject_type.eq(staff_channels::SUBJECT))
        .order(audit_events::created_at.asc())
        .select(audit_events::action)
        .load(&mut connection)
        .await
        .expect("the audit log must read");
    assert_eq!(
        actions,
        ["staff_channel.created", "staff_channel.destroyed"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_that_keeps_happening_is_posted_once_an_hour() {
    let Some(database) = TestDatabase::create("staff_channels_recurring").await else {
        return;
    };
    let deployment = Deployment::boot(&database).await;
    let (cookie, _operator_id) = deployment.operator("operator").await;
    let tracker = Arc::new(RecordingTracker::default());
    let _worker = deployment.worker(Some(Arc::clone(&tracker) as Arc<dyn Tracker>));
    deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "Errors",
                "kind": "slack",
                "address": deployment.services.slack("errors"),
                "event_types": [
                    staff_channels::ERROR_REPORT_FILED,
                    staff_channels::ERROR_REPORT_RECURRING,
                ],
            }),
        )
        .await;

    let fault = || Report::new(Source::Worker, "job.failed", "the nightly sweep failed");
    let mut connection = deployment.connection().await;
    reporting::record(&mut connection, &fault())
        .await
        .expect("the fault must be recorded");
    drop(connection);
    deployment.services.await_posts("errors", 1).await;

    // Two more within the hour are counted and posted nothing; an hour on,
    // the next one is told to the issue, and to the channel, with the count.
    let mut connection = deployment.connection().await;
    for _repeat in 0..2 {
        reporting::record(&mut connection, &fault())
            .await
            .expect("the repeat must be counted");
    }
    diesel::update(error_reports::table)
        .set(error_reports::checked_at.eq(Utc::now() - TimeDelta::hours(2)))
        .execute(&mut connection)
        .await
        .expect("the hour must pass");
    reporting::record(&mut connection, &fault())
        .await
        .expect("the repeat must be counted");
    drop(connection);

    deployment.a_minute_passes().await;
    let posts = deployment.services.await_posts("errors", 2).await;
    assert_eq!(
        title(&posts[1]),
        "Error recurring: [worker] the nightly sweep failed"
    );
    assert!(
        text_of(&posts[1]).contains("3 more since it was last reported, 4 in all."),
        "{}",
        posts[1],
    );
    assert_eq!(unlock(&tracker.comments).len(), 1, "the issue heard it too");
}

/// A tracker that files every issue it is handed and keeps every comment.
#[derive(Debug, Default)]
struct RecordingTracker {
    created: Mutex<Vec<NewIssue>>,
    comments: Mutex<Vec<(i64, String)>>,
}

impl Tracker for RecordingTracker {
    fn create<'a>(&'a self, issue: &'a NewIssue) -> TrackerFuture<'a, FiledIssue> {
        Box::pin(async move {
            let mut created = unlock(&self.created);
            created.push(issue.clone());
            let number = i64::try_from(created.len()).expect("a small count") + 100;
            Ok(FiledIssue {
                number,
                url: format!("https://github.com/o/r/issues/{number}"),
            })
        })
    }

    fn find_open<'a>(&'a self, _fingerprint: &'a str) -> TrackerFuture<'a, Option<FiledIssue>> {
        Box::pin(async { Ok(None) })
    }

    fn is_open(&self, _number: i64) -> TrackerFuture<'_, bool> {
        Box::pin(async { Ok(true) })
    }

    fn comment<'a>(&'a self, number: i64, body: &'a str) -> TrackerFuture<'a, ()> {
        Box::pin(async move {
            unlock(&self.comments).push((number, body.to_owned()));
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_cannot_go_is_given_up_without_wedging_its_channel() {
    let Some(database) = TestDatabase::create("staff_channels_given_up").await else {
        return;
    };
    let deployment = Deployment::boot(&database).await;
    let (cookie, _operator_id) = deployment.operator("operator").await;
    let _worker = deployment.worker(None);
    let created = deployment
        .add_channel(
            &cookie,
            &json!({
                "name": "Ops",
                "kind": "slack",
                "address": deployment.services.slack("ops"),
                "event_types": [SERVER_BROKEN, staff_channels::RELEASE_LIVE],
            }),
        )
        .await;
    let channel_id = created["id"].as_str().expect("an id").to_owned();
    let channel: Uuid = channel_id.parse().expect("a uuid");

    // A renderer that panics loses its message; the release behind it goes.
    deployment
        .emit(SERVER_BROKEN, json!({ "name": "Survival" }))
        .await;
    let mut boot = deployment.connection().await;
    staff_channels::announce_release(&mut boot, "3.0.0")
        .await
        .expect("the release must be recorded");
    drop(boot);
    let posts = deployment.services.await_posts("ops", 1).await;
    assert_eq!(title(&posts[0]), "Release 3.0.0 is live");
    deployment
        .await_statuses(channel, |statuses| {
            statuses
                == [
                    (SERVER_BROKEN.to_owned(), "dead".to_owned()),
                    (staff_channels::RELEASE_LIVE.to_owned(), "sent".to_owned()),
                ]
        })
        .await;
    // And the log still reads, the broken one by its label.
    let (status, _headers, log) = send(
        &deployment.operator_routes,
        "GET",
        &format!("/platform/staff-channels/{channel_id}/deliveries"),
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {log}");
    assert_eq!(log["deliveries"][1]["title"], "Server broken");

    // A service that rate limits every attempt pauses the channel rather than
    // holding it unseen.
    for _limited in 0..5 {
        deployment.services.script(
            "ops",
            Scripted {
                status: StatusCode::TOO_MANY_REQUESTS,
                headers: vec![("retry-after", "0")],
                body: "rate_limited",
            },
        );
    }
    let (status, _headers, _body) = send(
        &deployment.operator_routes,
        "POST",
        &format!("/platform/staff-channels/{channel_id}/test"),
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    deployment.services.await_posts("ops", 6).await;
    let paused = tokio::time::timeout(SETTLE_TIMEOUT, async {
        loop {
            let (_status, _headers, body) = send(
                &deployment.operator_routes,
                "GET",
                &format!("/platform/staff-channels/{channel_id}"),
                None,
                Some(&cookie),
            )
            .await;
            if body["staff_channel"]["active"] == false {
                return body["staff_channel"]["pause_reason"].clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the channel must pause");
    assert_eq!(paused, "Slack rate limited it 5 times in a row.");
}
