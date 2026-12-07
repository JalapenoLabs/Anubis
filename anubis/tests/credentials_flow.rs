//! Credentials in the database: replaced without a restart, checked, warned about, and rotated.
//!
//! Six narratives over one deployment each. An operator replaces Stripe's key
//! and the mail relay, and billing, email, and a second process all use the
//! new value without a restart. The environment seeds each credential once. A
//! refused key and a near expiry warn operators once each. The operator
//! surface admits operators alone and never hands a secret back. Rotating
//! `ANUBIS_SECRET_KEY` reseals every stored secret. And the GitHub token
//! error reports are filed with comes from the store, its expiry read from
//! GitHub's own answer.
//!
//! Stripe, GitHub, and the SMTP relay are fakes on loopback ports. Every key
//! and token here is generated for the test; none is real.
//!
//! Requires `DATABASE_URL`; without it the tests log a skip and pass. CI
//! always provides one.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anubis::auth::secret_box::{self, SecretKey};
use anubis::billing::PlanSet;
use anubis::config::AppConfig;
use anubis::credentials::{
    Catalog, Change, Check, CheckCredentials, CheckFuture, Credentials, Definition, Event,
    GitHubRepository, Relay, RelayFuture, Verdict,
};
use anubis::db::DbPool;
use anubis::mail::{Email, EmailKind, Mailer};
use anubis::reporting::github::{self, Target, Usage};
use anubis::roles::RoleSet;
use anubis::schema::{audit_events, credentials, jobs, notifications, users};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{TimeDelta, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde_json::{Value, json};
use support::{Harness, TestDatabase, register, send};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use uuid::Uuid;

/// Operators manage credentials; a support role operates and manages none.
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
  support:
    scopes: [platform]
    models:
      Ledger: [read]
";

/// One plan to buy, so a checkout has something to open.
const BILLING_YML: &str = "
plans:
  - key: free
    name: Free
  - key: pro
    name: Pro
    prices:
      monthly:
        stripe_price_id: price_pro_monthly
        amount: 2900
        currency: usd
";

/// The key the fake Stripe refuses, as a revoked key would be.
const REVOKED_STRIPE_KEY: &str = "sk_test_revoked_generated";

/// The token the fake GitHub accepts; any other is refused.
const GOOD_GITHUB_TOKEN: &str = "github_pat_generated_for_this_test";

/// When the fake GitHub says that token expires.
const GITHUB_TOKEN_EXPIRY: &str = "2027-03-01 12:00:00 UTC";

/// How long a second process may take to hear a change.
const PROPAGATION_TIMEOUT: Duration = Duration::from_secs(10);

fn unlock<Guarded>(guarded: &Mutex<Guarded>) -> MutexGuard<'_, Guarded> {
    guarded.lock().expect("the test lock must not be poisoned")
}

/// Every event the store relayed, as a staff channel would receive them.
#[derive(Debug, Clone, Default)]
struct Relayed(Arc<Mutex<Vec<Event>>>);

impl Relayed {
    fn events(&self) -> Vec<Event> {
        unlock(&self.0).clone()
    }
}

impl Relay for Relayed {
    fn relay<'a>(
        &'a self,
        _connection: &'a mut AsyncPgConnection,
        event: &'a Event,
    ) -> RelayFuture<'a> {
        unlock(&self.0).push(event.clone());
        Box::pin(async { Ok(()) })
    }
}

/// The `Authorization` header of every call the fake Stripe took, by path.
type StripeLog = Arc<Mutex<Vec<(String, String)>>>;

/// Serves the Stripe calls the framework makes: the balance a check reads, and
/// the customer and session a checkout opens. The balance refuses
/// [`REVOKED_STRIPE_KEY`] the way Stripe refuses a revoked key.
async fn fake_stripe() -> (String, StripeLog) {
    let log: StripeLog = Arc::default();
    let router = Router::new()
        .route("/v1/balance", get(stripe_balance))
        .route("/v1/customers", post(stripe_customer))
        .route("/v1/checkout/sessions", post(stripe_session))
        .with_state(Arc::clone(&log));
    (serve(router).await, log)
}

async fn stripe_balance(State(log): State<StripeLog>, headers: HeaderMap) -> impl IntoResponse {
    let authorization = authorization(&headers);
    unlock(&log).push(("/v1/balance".to_owned(), authorization.clone()));
    if authorization.ends_with(REVOKED_STRIPE_KEY) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": {
                    "type": "invalid_request_error",
                    "message": "Invalid API Key provided: sk_test_****ated",
                },
            })),
        );
    }
    (StatusCode::OK, Json(json!({ "object": "balance" })))
}

async fn stripe_customer(State(log): State<StripeLog>, headers: HeaderMap) -> Json<Value> {
    unlock(&log).push(("/v1/customers".to_owned(), authorization(&headers)));
    Json(json!({ "id": "cus_test_generated", "object": "customer" }))
}

async fn stripe_session(State(log): State<StripeLog>, headers: HeaderMap) -> Json<Value> {
    unlock(&log).push(("/v1/checkout/sessions".to_owned(), authorization(&headers)));
    Json(json!({
        "id": "cs_test_generated",
        "object": "checkout.session",
        "url": "https://checkout.stripe.com/c/pay/cs_test_generated",
    }))
}

/// Serves `GET /repos/{owner}/{name}`, accepting [`GOOD_GITHUB_TOKEN`] alone and
/// stating its expiry the way GitHub does.
async fn fake_github() -> String {
    serve(Router::new().route("/repos/{owner}/{name}", get(github_repository))).await
}

async fn github_repository(headers: HeaderMap) -> impl IntoResponse {
    let mut answer = HeaderMap::new();
    if authorization(&headers) != format!("Bearer {GOOD_GITHUB_TOKEN}") {
        return (
            StatusCode::UNAUTHORIZED,
            answer,
            Json(json!({ "message": "Bad credentials" })),
        );
    }
    answer.insert(
        "github-authentication-token-expiration",
        GITHUB_TOKEN_EXPIRY.parse().expect("a valid header value"),
    );
    (
        StatusCode::OK,
        answer,
        Json(json!({ "full_name": "acme/app" })),
    )
}

fn authorization(headers: &HeaderMap) -> String {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

/// Serves `router` on a loopback port, answering its base URL.
async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port must be free");
    let address = listener.local_addr().expect("the fake has an address");
    tokio::spawn(async move {
        let _served = axum::serve(listener, router).await;
    });
    format!("http://{address}")
}

/// Accepts one SMTP session and answers the address its envelope came from.
async fn fake_relay() -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port must be free");
    let port = listener
        .local_addr()
        .expect("the relay has an address")
        .port();

    let session = tokio::spawn(async move {
        let (stream, _peer) = listener.accept().await.expect("the mailer must connect");
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut mail_from = String::new();
        let mut in_data = false;
        writer
            .write_all(b"220 relay.test ESMTP\r\n")
            .await
            .expect("the relay must greet");

        while let Some(line) = lines.next_line().await.expect("the mailer must send lines") {
            let command = line.to_ascii_uppercase();
            let answer = if in_data {
                if line != "." {
                    continue;
                }
                in_data = false;
                "250 queued"
            } else if command.starts_with("MAIL FROM:") {
                mail_from = line["MAIL FROM:".len()..].trim().to_owned();
                "250 ok"
            } else if command.starts_with("DATA") {
                in_data = true;
                "354 go ahead"
            } else if command.starts_with("QUIT") {
                break;
            } else {
                "250 ok"
            };
            writer
                .write_all(format!("{answer}\r\n").as_bytes())
                .await
                .expect("the relay must answer");
            if answer == "250 queued" {
                break;
            }
        }
        mail_from
    });
    (port, session)
}

/// How many connections a [`counting_relay`] accepted, and how many messages it queued.
#[derive(Debug, Clone, Default)]
struct RelayCounts {
    connections: Arc<AtomicUsize>,
    messages: Arc<AtomicUsize>,
}

/// A relay that keeps every connection open for as many messages as it is sent.
async fn counting_relay() -> (u16, RelayCounts) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port must be free");
    let port = listener
        .local_addr()
        .expect("the relay has an address")
        .port();
    let counts = RelayCounts::default();

    let counted = counts.clone();
    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            counted.connections.fetch_add(1, Ordering::SeqCst);
            let counted = counted.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let mut in_data = false;
                writer
                    .write_all(b"220 relay.test ESMTP\r\n")
                    .await
                    .expect("the relay must greet");
                while let Ok(Some(line)) = lines.next_line().await {
                    let command = line.to_ascii_uppercase();
                    let answer = if in_data {
                        if line != "." {
                            continue;
                        }
                        in_data = false;
                        counted.messages.fetch_add(1, Ordering::SeqCst);
                        "250 queued"
                    } else if command.starts_with("DATA") {
                        in_data = true;
                        "354 go ahead"
                    } else if command.starts_with("QUIT") {
                        break;
                    } else {
                        "250 ok"
                    };
                    let answered = writer.write_all(format!("{answer}\r\n").as_bytes()).await;
                    if answered.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (port, counts)
}

/// A relay that refuses one kind of event, as a staff channel's queue might.
#[derive(Debug, Clone)]
struct RefusingRelay(&'static str);

impl Relay for RefusingRelay {
    fn relay<'a>(
        &'a self,
        _connection: &'a mut AsyncPgConnection,
        event: &'a Event,
    ) -> RelayFuture<'a> {
        let refuses = event.kind() == self.0;
        Box::pin(async move {
            if refuses {
                return Err(diesel::result::Error::QueryBuilderError(
                    "the channel refused the event".into(),
                ));
            }
            Ok(())
        })
    }
}

/// A check that waits to be released, then refuses whatever value it was asked about.
#[derive(Debug, Clone, Default)]
struct HeldCheck {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl Check for HeldCheck {
    fn check<'a>(&'a self, value: &'a str, _credentials: &'a Credentials) -> CheckFuture<'a> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            Verdict::Refused(format!("the provider refused {value}"))
        })
    }
}

/// Opens a store over `pool` with `catalog` and `relay`, seeding nothing.
async fn open_with(
    pool: &DbPool,
    config: &AppConfig,
    catalog: Catalog,
    relay: impl Relay,
) -> Credentials {
    let roles = RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
    Credentials::builder(pool.clone(), config, &roles)
        .catalog(catalog)
        .relay(relay)
        .seed_from(|_name| None)
        .start()
        .await
        .expect("the store must open")
}

/// The configuration a deployment boots with, pointed at the fake Stripe.
fn config(stripe_base: &str, key: &SecretKey) -> AppConfig {
    let stripe_base = stripe_base.to_owned();
    let key = key.to_base64();
    AppConfig::from_lookup(move |name| match name {
        "ANUBIS_ENV" => Some("test".to_owned()),
        "APP_URL" => Some("https://app.example.com".to_owned()),
        "RATE_LIMIT_DISABLED" => Some("true".to_owned()),
        "ANUBIS_SECRET_KEY" => Some(key.clone()),
        "STRIPE_API_BASE" => Some(stripe_base.clone()),
        _other => None,
    })
    .expect("the test config must parse")
}

/// The framework's credentials, plus a public setting the application declares,
/// with the GitHub check pointed at `github_base`.
fn catalog(github_base: &str) -> Catalog {
    Catalog::framework()
        .define(Definition::public_setting(
            "ANALYTICS_ID",
            "Analytics",
            "Measurement ID",
        ))
        .with_check(
            anubis::credentials::REPORTING_GITHUB_TOKEN,
            GitHubRepository::with_api_root(github_base),
        )
}

/// Opens the store the way an application's boot does, seeding from `seeds`.
async fn open(
    pool: &DbPool,
    config: &AppConfig,
    github_base: &str,
    seeds: &[(&str, &str)],
    relayed: &Relayed,
) -> Credentials {
    let roles = RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
    let seeds: Vec<(String, String)> = seeds
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    Credentials::builder(pool.clone(), config, &roles)
        .catalog(catalog(github_base))
        .relay(relayed.clone())
        .seed_from(move |name| {
            seeds
                .iter()
                .find(|(seeded, _value)| seeded == name)
                .map(|(_name, value)| value.clone())
        })
        .start()
        .await
        .expect("the store must open")
}

/// The operator surface and billing, over one store, behind the guard layer.
fn operator_routes(pool: &DbPool, config: &AppConfig, credentials: &Credentials) -> Router {
    let roles = RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
    let plans = PlanSet::from_yaml(BILLING_YML).expect("plans must parse");
    Router::new()
        .nest(
            "/platform",
            anubis::credentials::router(credentials.clone()),
        )
        .nest(
            "/billing",
            anubis::billing::router(pool.clone(), roles.clone(), plans, config, credentials),
        )
        .layer(anubis::guard::layer(pool.clone(), roles))
}

/// Registers an account holding `platform_role`, answering its session and id.
async fn platform_account(harness: &Harness, platform_role: &str) -> (String, Uuid) {
    let email = format!("{platform_role}-{}@example.com", Uuid::new_v4());
    let cookie = register(&harness.router, &email).await;
    let mut connection = harness.pool.get().await.expect("a connection");
    let id = diesel::update(users::table.filter(users::email.eq(&email)))
        .set(users::platform_roles.eq(vec![platform_role.to_owned()]))
        .returning(users::id)
        .get_result(&mut connection)
        .await
        .expect("the role must be granted");
    (cookie, id)
}

/// The organization an account was bootstrapped into.
async fn organization_of(harness: &Harness, cookie: &str) -> Uuid {
    let (status, _headers, body) = send(
        &harness.router,
        "GET",
        "/tenancy/memberships",
        None,
        Some(cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    body["organizations"][0]["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("registration bootstraps one organization")
}

/// The kinds and titles of every notification `user_id` received, oldest first.
async fn notices(pool: &DbPool, user_id: Uuid) -> Vec<(String, String)> {
    let mut connection = pool.get().await.expect("a connection");
    notifications::table
        .filter(notifications::user_id.eq(user_id))
        .order(notifications::created_at.asc())
        .select((notifications::kind, notifications::title))
        .load(&mut connection)
        .await
        .expect("notifications must read")
}

/// The audit actions recorded about credentials, oldest first, with their change sets.
async fn audited(pool: &DbPool) -> Vec<(String, Option<String>, Value)> {
    let mut connection = pool.get().await.expect("a connection");
    audit_events::table
        .filter(audit_events::subject_type.eq(anubis::credentials::SUBJECT))
        .order(audit_events::created_at.asc())
        .select((
            audit_events::action,
            audit_events::subject_label,
            audit_events::changes,
        ))
        .load(&mut connection)
        .await
        .expect("the audit log must read")
}

/// The stored row's sealed value, as a database dump would show it.
async fn sealed(pool: &DbPool, name: &str) -> Option<String> {
    let mut connection = pool.get().await.expect("a connection");
    credentials::table
        .filter(credentials::name.eq(name))
        .select(credentials::sealed_value)
        .first(&mut connection)
        .await
        .expect("the row must exist")
}

/// Waits until `credentials` reads `expected` under `name`, without asking it to.
async fn heard(credentials: &Credentials, name: &str, expected: Option<&str>) {
    let waited = tokio::time::timeout(PROPAGATION_TIMEOUT, async {
        loop {
            let value = credentials.get(name);
            if value.as_ref().map(anubis::credentials::Secret::expose) == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        waited.is_ok(),
        "the second process never heard {name} change to {expected:?}"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: a value replaced once reaches billing, mail, and a second process"
)]
async fn a_replaced_credential_takes_effect_everywhere_without_a_restart() {
    let Some(database) = TestDatabase::create("credentials_replace").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let key = SecretKey::generate();
    let config = config(&stripe_base, &key);
    let relayed = Relayed::default();

    // Two processes over one database: the API, and a worker beside it.
    let api = open(&harness.pool, &config, &github_base, &[], &relayed).await;
    let worker = open(&harness.pool, &config, &github_base, &[], &relayed).await;
    let routes = operator_routes(&harness.pool, &config, &api);

    let (operator, _operator_id) = platform_account(&harness, "operator").await;
    let owner = register(
        &harness.router,
        &format!("owner-{}@example.com", Uuid::new_v4()),
    )
    .await;
    let organization_id = organization_of(&harness, &owner).await;
    let billing_path = format!("/billing/organizations/{organization_id}");
    let purchase = json!({ "plan_key": "pro", "interval": "monthly" });

    // 1. Nothing stored: billing is off, and says so.
    let (status, _headers, body) = send(&routes, "GET", &billing_path, None, Some(&owner)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["billing_enabled"], false, "body: {body}");
    let (status, _headers, body) = send(
        &routes,
        "POST",
        &format!("{billing_path}/checkout"),
        Some(&purchase),
        Some(&owner),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");

    // 2. The operator stores a key. It is checked at once, sealed at rest, and
    //    billing is on for the very next request.
    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY",
        Some(&json!({ "value": "sk_test_first_generated" })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["check"]["outcome"], "working", "body: {body}");
    assert_eq!(body["credential"]["status"], "working", "body: {body}");
    assert!(
        body["credential"]["value"].is_null(),
        "a secret is never handed back: {body}"
    );
    assert!(
        !body.to_string().contains("sk_test_first_generated"),
        "body: {body}"
    );
    let at_rest = sealed(&harness.pool, "STRIPE_SECRET_KEY")
        .await
        .expect("a secret is sealed");
    assert!(
        at_rest.starts_with("v1:"),
        "sealed with secret_box: {at_rest}"
    );
    assert!(
        !at_rest.contains("sk_test_first"),
        "never stored in the clear"
    );

    let (status, _headers, body) = send(
        &routes,
        "POST",
        &format!("{billing_path}/checkout"),
        Some(&purchase),
        Some(&owner),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let used_for_checkout = |log: &StripeLog| -> Vec<String> {
        unlock(log)
            .iter()
            .filter(|(path, _key)| path == "/v1/checkout/sessions")
            .map(|(_path, key)| key.clone())
            .collect()
    };
    assert_eq!(
        used_for_checkout(&stripe_log),
        ["Bearer sk_test_first_generated"]
    );

    // 3. The worker, a process that was never asked, hears it.
    heard(
        &worker,
        "STRIPE_SECRET_KEY",
        Some("sk_test_first_generated"),
    )
    .await;
    assert_eq!(
        worker.stripe().map(|stripe| stripe.secret_key().to_owned()),
        Some("sk_test_first_generated".to_owned())
    );

    // 4. Replaced: the next checkout uses the new key, and so does the worker.
    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY",
        Some(&json!({ "value": "sk_test_second_generated" })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (status, _headers, body) = send(
        &routes,
        "POST",
        &format!("{billing_path}/checkout"),
        Some(&purchase),
        Some(&owner),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        used_for_checkout(&stripe_log),
        [
            "Bearer sk_test_first_generated",
            "Bearer sk_test_second_generated"
        ]
    );
    heard(
        &worker,
        "STRIPE_SECRET_KEY",
        Some("sk_test_second_generated"),
    )
    .await;

    // 5. Mail: the log until a relay is stored, then the relay, with no rebuild
    //    of the mailer the worker already holds.
    let mailer = Mailer::from_credentials(&worker);
    let email = || {
        Email::new(
            EmailKind::Application("credentials_test"),
            "someone@example.com",
            "Hello",
            "A message.",
        )
    };
    mailer
        .send(email())
        .await
        .expect("the log backend delivers");

    let (port, relay) = fake_relay().await;
    let mut connection = harness.pool.get().await.expect("a connection");
    let context = anubis::audit::Context::system();
    api.set(
        &mut connection,
        &context,
        "SMTP_URL",
        &format!("smtp://127.0.0.1:{port}"),
        None,
    )
    .await
    .expect("a relay URL is stored");
    api.set(
        &mut connection,
        &context,
        "MAIL_FROM",
        "Acme <no-reply@acme.example>",
        None,
    )
    .await
    .expect("a sender is stored");
    heard(&worker, "MAIL_FROM", Some("Acme <no-reply@acme.example>")).await;

    mailer
        .send(email())
        .await
        .expect("the stored relay delivers");
    let mail_from = tokio::time::timeout(PROPAGATION_TIMEOUT, relay)
        .await
        .expect("the relay session must finish")
        .expect("the relay must not panic");
    assert_eq!(mail_from, "<no-reply@acme.example>");

    // 6. Every change was audited and relayed, and none carried a value.
    let actions: Vec<(String, Option<String>)> = audited(&harness.pool)
        .await
        .into_iter()
        .map(|(action, label, _changes)| (action, label))
        .collect();
    assert_eq!(
        actions,
        [
            (
                "credential.set".to_owned(),
                Some("STRIPE_SECRET_KEY".to_owned())
            ),
            (
                "credential.replaced".to_owned(),
                Some("STRIPE_SECRET_KEY".to_owned())
            ),
            ("credential.set".to_owned(), Some("SMTP_URL".to_owned())),
            ("credential.set".to_owned(), Some("MAIL_FROM".to_owned())),
        ]
    );
    let events = relayed.events();
    assert_eq!(events.len(), 4, "{events:?}");
    assert!(
        events
            .iter()
            .all(|event| event.kind() == "credential.changed")
    );
    let rendered = format!("{events:?}");
    for value in ["sk_test_first", "sk_test_second", "smtp://"] {
        assert!(
            !rendered.contains(value),
            "an event carried a value: {rendered}"
        );
    }
}

#[tokio::test]
async fn the_environment_seeds_each_credential_once() {
    let Some(database) = TestDatabase::create("credentials_seed").await else {
        return;
    };
    let pool = database.pool().await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let relayed = Relayed::default();

    // An application upgrading onto the store keeps the .env it has.
    let seeds = [
        ("STRIPE_SECRET_KEY", "sk_test_seeded_generated"),
        ("MAIL_FROM", "Acme <no-reply@acme.example>"),
        ("NOT_DECLARED", "ignored"),
    ];
    let first = open(&pool, &config, &github_base, &seeds, &relayed).await;
    assert_eq!(
        first
            .get("STRIPE_SECRET_KEY")
            .map(|value| value.expose().to_owned()),
        Some("sk_test_seeded_generated".to_owned())
    );
    assert!(
        first.get("NOT_DECLARED").is_none(),
        "only declared names seed"
    );
    let seeded: Vec<(String, Option<String>)> = audited(&pool)
        .await
        .into_iter()
        .map(|(action, label, _changes)| (action, label))
        .collect();
    assert_eq!(seeded.len(), 2, "{seeded:?}");

    // A second boot, with another value in the environment, changes nothing.
    let changed_env = [("STRIPE_SECRET_KEY", "sk_test_other_generated")];
    let second = open(&pool, &config, &github_base, &changed_env, &relayed).await;
    assert_eq!(
        second
            .get("STRIPE_SECRET_KEY")
            .map(|value| value.expose().to_owned()),
        Some("sk_test_seeded_generated".to_owned()),
        "the store is the source of truth once it holds a name"
    );

    // A variable left behind is not even validated once the store holds the
    // name: a malformed one does not stop the boot.
    let malformed = [("STRIPE_SECRET_KEY", "pk_live_left_behind")];
    let fourth = open(&pool, &config, &github_base, &malformed, &relayed).await;
    assert_eq!(
        fourth
            .get("STRIPE_SECRET_KEY")
            .map(|value| value.expose().to_owned()),
        Some("sk_test_seeded_generated".to_owned())
    );

    // A cleared credential stays cleared, whatever the environment still says.
    let mut connection = pool.get().await.expect("a connection");
    second
        .clear(
            &mut connection,
            &anubis::audit::Context::system(),
            "STRIPE_SECRET_KEY",
        )
        .await
        .expect("the value clears");
    let third = open(&pool, &config, &github_base, &seeds, &relayed).await;
    assert!(
        third.get("STRIPE_SECRET_KEY").is_none(),
        "a deleted secret never comes back"
    );

    // An environment value its definition refuses stops the boot.
    let roles = RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
    let refused = Credentials::builder(pool.clone(), &config, &roles)
        .seed_from(|name| (name == "SMTP_URL").then(|| "https://not-a-relay.example".to_owned()))
        .start()
        .await
        .expect_err("a malformed seed stops the boot");
    assert!(refused.is_invalid(), "{refused}");
    assert!(
        !refused.to_string().contains("not-a-relay"),
        "never quoted: {refused}"
    );

    // Every boot found the daily pass already waiting, and queued no other.
    let passes: i64 = jobs::table
        .filter(jobs::kind.eq("check_credentials"))
        .count()
        .get_result(&mut connection)
        .await
        .expect("the queue must read");
    assert_eq!(passes, 1);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: a refusal and an expiry, each warned about once"
)]
async fn a_refusal_and_an_expiry_warn_operators_once_each() {
    let Some(database) = TestDatabase::create("credentials_warnings").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let relayed = Relayed::default();
    let credentials = open(&harness.pool, &config, &github_base, &[], &relayed).await;
    let routes = operator_routes(&harness.pool, &config, &credentials);
    let (operator, operator_id) = platform_account(&harness, "operator").await;
    let (_support, support_id) = platform_account(&harness, "support").await;

    // 1. A revoked key: refused with Stripe's words, and operators told once.
    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY",
        Some(&json!({ "value": REVOKED_STRIPE_KEY })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["check"]["outcome"], "refused", "body: {body}");
    assert_eq!(body["credential"]["status"], "refused", "body: {body}");
    let refusal = body["credential"]["refusal"].as_str().unwrap_or_default();
    assert!(refusal.contains("Invalid API Key provided"), "body: {body}");

    let (status, _headers, body) = send(
        &routes,
        "POST",
        "/platform/credentials/STRIPE_SECRET_KEY/verify",
        None,
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["check"]["outcome"], "refused", "body: {body}");
    assert_eq!(
        notices(&harness.pool, operator_id).await,
        [(
            "credential.failed".to_owned(),
            "Stripe Secret key was refused".to_owned()
        )],
        "a second refusal is not news"
    );
    assert!(
        notices(&harness.pool, support_id).await.is_empty(),
        "an operator who cannot read credentials is not told"
    );
    let failed = relayed
        .events()
        .into_iter()
        .filter(|event| event.kind() == "credential.failed")
        .count();
    assert_eq!(failed, 1);

    // 2. A working key clears the refusal, so the next refusal is news again.
    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY",
        Some(&json!({ "value": "sk_test_working_generated" })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["credential"]["status"], "working", "body: {body}");
    assert!(body["credential"]["refusal"].is_null(), "body: {body}");

    // 3. An expiry typed in ten days out: the daily pass warns at 14 days, once.
    let expires_at = Utc::now() + TimeDelta::days(10);
    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY/expiry",
        Some(&json!({ "expires_at": expires_at })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["credential"]["expiry_source"], "typed", "body: {body}");

    let pass = || CheckCredentials {
        scheduled_for: Utc::now(),
    };
    credentials.run_checks(pass()).await.expect("the pass runs");
    credentials
        .run_checks(pass())
        .await
        .expect("the pass runs again");
    let expiring: Vec<String> = notices(&harness.pool, operator_id)
        .await
        .into_iter()
        .filter(|(kind, _title)| kind == "credential.expiring")
        .map(|(_kind, title)| title)
        .collect();
    assert_eq!(expiring, ["Stripe Secret key expires in 10 days"]);

    // 4. Moved to three days out: the 7-day warning is due, and only it.
    let mut connection = harness.pool.get().await.expect("a connection");
    credentials
        .set_expiry(
            &mut connection,
            &anubis::audit::Context::system(),
            "STRIPE_SECRET_KEY",
            Some(Utc::now() + TimeDelta::days(3)),
        )
        .await
        .expect("the expiry moves");
    credentials.run_checks(pass()).await.expect("the pass runs");
    let expiring: Vec<String> = notices(&harness.pool, operator_id)
        .await
        .into_iter()
        .filter(|(kind, _title)| kind == "credential.expiring")
        .map(|(_kind, title)| title)
        .collect();
    assert_eq!(
        expiring,
        [
            "Stripe Secret key expires in 10 days",
            "Stripe Secret key expires in 3 days"
        ]
    );
    let relayed_expiries: Vec<i64> = relayed
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Expiring { days_left, .. } => Some(days_left),
            _other => None,
        })
        .collect();
    assert_eq!(relayed_expiries, [10, 3]);

    // 5. The audit log says when the expiry moved, and never what the key was.
    let expiry_changes: Vec<Value> = audited(&harness.pool)
        .await
        .into_iter()
        .filter(|(action, _label, _changes)| action == "credential.expiry_changed")
        .map(|(_action, _label, changes)| changes)
        .collect();
    assert_eq!(expiry_changes.len(), 2, "{expiry_changes:?}");
    assert!(expiry_changes[0]["expires_at"]["old"].is_null());
    let audit = format!("{:?}", audited(&harness.pool).await);
    assert!(
        !audit.contains("sk_test"),
        "the audit log carried a value: {audit}"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: who reaches the surface, and everything it answers them"
)]
async fn the_operator_surface_admits_operators_and_never_hands_back_a_secret() {
    let Some(database) = TestDatabase::create("credentials_surface").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let key = SecretKey::generate();
    let config = config(&stripe_base, &key);
    let relayed = Relayed::default();
    let seeds = [
        ("ANALYTICS_ID", "G-GENERATED1"),
        ("MAIL_FROM", "Acme <no-reply@acme.example>"),
        ("STRIPE_WEBHOOK_SECRET", "whsec_generated"),
    ];
    let credentials = open(&harness.pool, &config, &github_base, &seeds, &relayed).await;
    let routes = operator_routes(&harness.pool, &config, &credentials);

    // Nobody but an operator granted the subject reaches it.
    let member = register(
        &harness.router,
        &format!("member-{}@example.com", Uuid::new_v4()),
    )
    .await;
    let (status, _headers, _body) =
        send(&routes, "GET", "/platform/credentials", None, Some(&member)).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the surface does not announce itself"
    );
    let (support, _support_id) = platform_account(&harness, "support").await;
    let (status, _headers, _body) = send(
        &routes,
        "GET",
        "/platform/credentials",
        None,
        Some(&support),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The operator reads every declared credential: settings with their
    // values, secrets without, and what does not fit together.
    let (operator, _operator_id) = platform_account(&harness, "operator").await;
    let (status, _headers, body) = send(
        &routes,
        "GET",
        "/platform/credentials",
        None,
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let by_name = |name: &str| -> Value {
        body["credentials"]
            .as_array()
            .and_then(|all| all.iter().find(|entry| entry["name"] == name).cloned())
            .unwrap_or_else(|| panic!("{name} must be listed: {body}"))
    };
    assert_eq!(
        by_name("MAIL_FROM")["value"],
        "Acme <no-reply@acme.example>"
    );
    assert_eq!(by_name("MAIL_FROM")["status"], "unverified");
    assert_eq!(by_name("STRIPE_WEBHOOK_SECRET")["kind"], "secret");
    assert!(
        by_name("STRIPE_WEBHOOK_SECRET")["value"].is_null(),
        "body: {body}"
    );
    assert_eq!(by_name("SMTP_URL")["status"], "unset");
    assert_eq!(by_name("ANALYTICS_ID")["kind"], "public_setting");
    assert!(
        !body.to_string().contains("whsec_generated"),
        "body: {body}"
    );
    let problems = body["problems"].to_string();
    assert!(
        problems.contains("STRIPE_SECRET_KEY"),
        "a secret without its key: {problems}"
    );

    // A value its definition refuses is refused in words, never quoted back.
    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY",
        Some(&json!({ "value": "pk_live_publishable_generated" })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(!body.to_string().contains("pk_live"), "body: {body}");

    // Undeclared names and checks a credential does not declare are refused.
    let (status, _headers, _body) = send(
        &routes,
        "PUT",
        "/platform/credentials/NOT_DECLARED",
        Some(&json!({ "value": "anything" })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _headers, _body) = send(
        &routes,
        "POST",
        "/platform/credentials/MAIL_FROM/verify",
        None,
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A browser reads the public settings, and nothing else.
    let (status, _headers, body) =
        send(&routes, "GET", "/platform/public-settings", None, None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        body,
        json!({ "settings": { "ANALYTICS_ID": "G-GENERATED1" } })
    );

    // A value sealed under some other key reads as unreadable, not as set.
    let mut connection = harness.pool.get().await.expect("a connection");
    let stranger = secret_box::encrypt(&SecretKey::generate(), "whsec_lost");
    diesel::update(credentials::table.filter(credentials::name.eq("STRIPE_WEBHOOK_SECRET")))
        .set(credentials::sealed_value.eq(stranger))
        .execute(&mut connection)
        .await
        .expect("the row updates");
    let (status, _headers, body) = send(
        &routes,
        "GET",
        "/platform/credentials",
        None,
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let webhook = body["credentials"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|entry| entry["name"] == "STRIPE_WEBHOOK_SECRET")
                .cloned()
        })
        .expect("listed");
    assert_eq!(webhook["status"], "unreadable", "body: {body}");

    // Clearing keeps the name, and reads as unset.
    let (status, _headers, body) = send(
        &routes,
        "DELETE",
        "/platform/credentials/MAIL_FROM",
        None,
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["credential"]["status"], "unset", "body: {body}");
    assert!(body["credential"]["value"].is_null(), "body: {body}");
}

#[tokio::test]
async fn a_setting_declared_a_secret_later_is_sealed_and_never_served() {
    let Some(database) = TestDatabase::create("credentials_redeclared").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let relayed = Relayed::default();

    // Declared public, and served to browsers.
    let seeds = [("ANALYTICS_ID", "G-REDECLARED1")];
    let public = open(&harness.pool, &config, &github_base, &seeds, &relayed).await;
    assert_eq!(public.public_settings().len(), 1);
    drop(public);

    // The application then declares the same name a secret.
    let roles = RoleSet::from_yaml(ROLES_YML).expect("roles must parse");
    let secret = Credentials::builder(harness.pool.clone(), &config, &roles)
        .catalog(Catalog::framework().define(Definition::secret(
            "ANALYTICS_ID",
            "Analytics",
            "Measurement ID",
        )))
        .seed_from(|_name| None)
        .start()
        .await
        .expect("the store must open");

    assert!(
        secret.public_settings().is_empty(),
        "a secret is never public"
    );
    let at_rest = sealed(&harness.pool, "ANALYTICS_ID")
        .await
        .expect("the boot that meets the new declaration seals the value");
    assert!(!at_rest.contains("G-REDECLARED1"), "{at_rest}");
    assert_eq!(
        secret
            .get("ANALYTICS_ID")
            .map(|value| value.expose().to_owned()),
        Some("G-REDECLARED1".to_owned()),
        "sealing changes how it is kept, not what it is"
    );

    let routes = operator_routes(&harness.pool, &config, &secret);
    let (operator, _operator_id) = platform_account(&harness, "operator").await;
    let (status, _headers, body) = send(
        &routes,
        "GET",
        "/platform/credentials",
        None,
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(!body.to_string().contains("G-REDECLARED1"), "body: {body}");
}

#[tokio::test]
async fn a_verdict_about_a_replaced_value_is_dropped() {
    let Some(database) = TestDatabase::create("credentials_stale_verdict").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let held = HeldCheck::default();
    let catalog = Catalog::framework()
        .define(Definition::secret("ACME_TOKEN", "Acme", "Token").check(held.clone()));
    let credentials = open_with(&harness.pool, &config, catalog, Relayed::default()).await;
    let (_operator, operator_id) = platform_account(&harness, "operator").await;

    let mut connection = harness.pool.get().await.expect("a connection");
    let context = anubis::audit::Context::system();
    credentials
        .set(&mut connection, &context, "ACME_TOKEN", "old-token", None)
        .await
        .expect("stored");
    credentials.refresh().await.expect("reloads");

    // The check of the old value is in flight when the operator replaces it.
    let checking = tokio::spawn({
        let credentials = credentials.clone();
        async move { credentials.verify("ACME_TOKEN").await }
    });
    held.entered.notified().await;
    credentials
        .set(&mut connection, &context, "ACME_TOKEN", "new-token", None)
        .await
        .expect("replaced");
    held.release.notify_one();
    let verdict = checking
        .await
        .expect("the check finishes")
        .expect("the check answers");
    assert_eq!(
        verdict,
        Verdict::Refused("the provider refused old-token".to_owned())
    );

    // The refusal was about the old value, so nothing is recorded against the new one.
    let refused_at: Option<chrono::DateTime<Utc>> = credentials::table
        .filter(credentials::name.eq("ACME_TOKEN"))
        .select(credentials::refused_at)
        .first(&mut connection)
        .await
        .expect("the row reads");
    assert!(refused_at.is_none(), "the replacement was never refused");
    assert!(notices(&harness.pool, operator_id).await.is_empty());
}

#[tokio::test]
async fn an_unrelated_change_keeps_the_relays_connection() {
    let Some(database) = TestDatabase::create("credentials_mail_pool").await else {
        return;
    };
    let pool = database.pool().await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let credentials = open_with(&pool, &config, Catalog::framework(), Relayed::default()).await;
    let (port, counts) = counting_relay().await;

    let mut connection = pool.get().await.expect("a connection");
    let context = anubis::audit::Context::system();
    let relay_url = format!("smtp://127.0.0.1:{port}");
    for (name, value) in [
        ("SMTP_URL", relay_url.as_str()),
        ("MAIL_FROM", "Acme <a@acme.example>"),
    ] {
        credentials
            .set(&mut connection, &context, name, value, None)
            .await
            .expect("stored");
    }
    credentials.refresh().await.expect("reloads");
    let mailer = Mailer::from_credentials(&credentials);
    let email = || {
        Email::new(
            EmailKind::Application("credentials_test"),
            "someone@example.com",
            "Hello",
            "A message.",
        )
    };
    mailer.send(email()).await.expect("the first email is sent");

    // Stripe's key has nothing to do with mail: the relay's pooled connection
    // carries the next email too.
    credentials
        .set(
            &mut connection,
            &context,
            "STRIPE_SECRET_KEY",
            "sk_test_unrelated_generated",
            None,
        )
        .await
        .expect("stored");
    credentials.refresh().await.expect("reloads");
    mailer
        .send(email())
        .await
        .expect("the second email is sent");

    // Spelled out, because Diesel's `RunQueryDsl::load` is also in scope.
    assert_eq!(AtomicUsize::load(&counts.messages, Ordering::SeqCst), 2);
    assert_eq!(
        AtomicUsize::load(&counts.connections, Ordering::SeqCst),
        1,
        "the transport was rebuilt for a change that was not the relay's"
    );
}

#[tokio::test]
async fn a_failing_pass_still_leaves_tomorrows_waiting() {
    let Some(database) = TestDatabase::create("credentials_pass_chain").await else {
        return;
    };
    let pool = database.pool().await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let credentials = open_with(
        &pool,
        &config,
        Catalog::framework(),
        RefusingRelay("credential.expiring"),
    )
    .await;

    let mut connection = pool.get().await.expect("a connection");
    let context = anubis::audit::Context::system();
    for (name, value) in [
        ("MAIL_FROM", "Acme <a@acme.example>"),
        ("DKIM_SELECTOR", "mail"),
    ] {
        credentials
            .set(
                &mut connection,
                &context,
                name,
                value,
                Some(Utc::now() + TimeDelta::days(5)),
            )
            .await
            .expect("stored");
    }
    diesel::delete(jobs::table.filter(jobs::kind.eq("check_credentials")))
        .execute(&mut connection)
        .await
        .expect("the boot's pass is taken away");

    // The relay refuses every expiry warning; the pass still finishes, and
    // tomorrow's is waiting whatever happened to today's.
    credentials
        .run_checks(CheckCredentials {
            scheduled_for: Utc::now(),
        })
        .await
        .expect("one row's warning cannot fail the pass");
    let waiting: Vec<chrono::DateTime<Utc>> = jobs::table
        .filter(jobs::kind.eq("check_credentials"))
        .select(jobs::run_at)
        .load(&mut connection)
        .await
        .expect("the queue reads");
    assert_eq!(waiting.len(), 1);
    assert!(
        waiting[0] > Utc::now() + TimeDelta::hours(23),
        "{waiting:?}"
    );
}

#[tokio::test]
async fn a_saved_value_answers_as_saved_when_its_check_cannot_be_recorded() {
    let Some(database) = TestDatabase::create("credentials_saved_check").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let credentials = open_with(
        &harness.pool,
        &config,
        Catalog::framework(),
        RefusingRelay("credential.failed"),
    )
    .await;
    let routes = operator_routes(&harness.pool, &config, &credentials);
    let (operator, _operator_id) = platform_account(&harness, "operator").await;

    let (status, _headers, body) = send(
        &routes,
        "PUT",
        "/platform/credentials/STRIPE_SECRET_KEY",
        Some(&json!({ "value": REVOKED_STRIPE_KEY })),
        Some(&operator),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the value is stored: {body}");
    assert_eq!(body["check"]["outcome"], "unavailable", "body: {body}");
    assert_eq!(body["credential"]["status"], "unverified", "body: {body}");
}

#[tokio::test]
async fn a_process_on_the_old_key_keeps_the_values_it_held() {
    let Some(database) = TestDatabase::create("credentials_old_key").await else {
        return;
    };
    let pool = database.pool().await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let old_key = SecretKey::generate();
    let relayed = Relayed::default();
    let seeds = [("STRIPE_SECRET_KEY", "sk_test_before_rotation")];
    let old_process = open(
        &pool,
        &config(&stripe_base, &old_key),
        &github_base,
        &seeds,
        &relayed,
    )
    .await;

    // A rotation reseals the value under a key this process does not have.
    let new_key = SecretKey::generate();
    let mut connection = pool.get().await.expect("a connection");
    diesel::update(credentials::table.filter(credentials::name.eq("STRIPE_SECRET_KEY")))
        .set(credentials::sealed_value.eq(secret_box::encrypt(&new_key, "sk_test_before_rotation")))
        .execute(&mut connection)
        .await
        .expect("resealed");

    let waited = tokio::time::timeout(PROPAGATION_TIMEOUT, async {
        let unreadable = || {
            old_process
                .problems()
                .iter()
                .any(|problem| problem.starts_with("STRIPE_SECRET_KEY cannot be opened"))
        };
        while !unreadable() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "the old process never heard the reseal");
    assert_eq!(
        old_process
            .get("STRIPE_SECRET_KEY")
            .map(|value| value.expose().to_owned()),
        Some("sk_test_before_rotation".to_owned()),
        "stale rather than switched off"
    );
    assert!(old_process.stripe().is_some(), "billing stays on");
}

#[tokio::test]
async fn rotating_the_key_reseals_every_stored_secret() {
    let Some(database) = TestDatabase::create("credentials_rotation").await else {
        return;
    };
    let pool = database.pool().await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let old_key = SecretKey::generate();
    let relayed = Relayed::default();
    let seeds = [
        ("STRIPE_SECRET_KEY", "sk_test_rotated_generated"),
        ("MAIL_FROM", "Acme <no-reply@acme.example>"),
    ];
    let before = open(
        &pool,
        &config(&stripe_base, &old_key),
        &github_base,
        &seeds,
        &relayed,
    )
    .await;
    let sealed_before = sealed(&pool, "STRIPE_SECRET_KEY").await;
    drop(before);

    // Mid-rotation: the new key with the old one beside it opens everything.
    let new_key = SecretKey::generate();
    let rotating = new_key.clone().with_previous(&old_key);
    let mut connection = pool.get().await.expect("a connection");
    let resealed = anubis::credentials::reseal_all(&mut connection, &rotating)
        .await
        .expect("the pass runs");
    assert_eq!(
        resealed.resealed, 1,
        "the one secret; the setting is not sealed"
    );
    assert!(resealed.unreadable.is_empty(), "{resealed:?}");
    assert_ne!(sealed(&pool, "STRIPE_SECRET_KEY").await, sealed_before);

    let again = anubis::credentials::reseal_all(&mut connection, &rotating)
        .await
        .expect("the pass runs again");
    assert_eq!(
        (again.resealed, again.current),
        (0, 1),
        "a second pass writes nothing"
    );

    // The previous key dropped: the new key alone opens the secret.
    let after = open(
        &pool,
        &config(&stripe_base, &new_key),
        &github_base,
        &[],
        &relayed,
    )
    .await;
    assert_eq!(
        after
            .get("STRIPE_SECRET_KEY")
            .map(|value| value.expose().to_owned()),
        Some("sk_test_rotated_generated".to_owned())
    );
    assert!(after.problems().is_empty(), "{:?}", after.problems());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: a token stored, checked, refused in use, and accepted again"
)]
async fn error_reports_file_with_the_stored_github_token() {
    let Some(database) = TestDatabase::create("credentials_github").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let (stripe_base, _stripe_log) = fake_stripe().await;
    let github_base = fake_github().await;
    let config = config(&stripe_base, &SecretKey::generate());
    let relayed = Relayed::default();
    let credentials = open(&harness.pool, &config, &github_base, &[], &relayed).await;
    let (_operator, operator_id) = platform_account(&harness, "operator").await;

    // Nothing stored: the tracker has nothing to file with.
    let tracker: &dyn github::Credentials = &credentials;
    assert!(tracker.target().await.expect("readable").is_none());

    // Stored and checked: the token reaches the repository, and GitHub's own
    // expiry replaces any typed in.
    let mut connection = harness.pool.get().await.expect("a connection");
    let context = anubis::audit::Context::system();
    credentials
        .set(
            &mut connection,
            &context,
            "REPORTING_GITHUB_REPOSITORY",
            "acme/app",
            None,
        )
        .await
        .expect("the repository is stored");
    credentials
        .set(
            &mut connection,
            &context,
            "REPORTING_GITHUB_TOKEN",
            GOOD_GITHUB_TOKEN,
            Some(Utc::now() + TimeDelta::days(400)),
        )
        .await
        .expect("the token is stored");
    credentials.refresh().await.expect("the store reloads");
    let target = tracker
        .target()
        .await
        .expect("readable")
        .expect("a repository and a token make a target");
    assert_eq!(target.repository(), "acme/app");

    let verdict = credentials
        .verify("REPORTING_GITHUB_TOKEN")
        .await
        .expect("the check runs");
    assert!(
        matches!(
            verdict,
            Verdict::Working {
                expires_at: Some(_)
            }
        ),
        "{verdict:?}"
    );
    let (expires_at, source): (Option<chrono::DateTime<Utc>>, Option<String>) = credentials::table
        .filter(credentials::name.eq("REPORTING_GITHUB_TOKEN"))
        .select((credentials::expires_at, credentials::expiry_source))
        .first(&mut connection)
        .await
        .expect("the row reads");
    assert_eq!(
        expires_at.map(|moment| moment.to_rfc3339()),
        Some("2027-03-01T12:00:00+00:00".to_owned())
    );
    assert_eq!(source.as_deref(), Some("provider"));

    // GitHub's own expiry replacing the typed one is a change like any other:
    // audited, and relayed, as the system's.
    let expiry_moves: Vec<Value> = audited(&harness.pool)
        .await
        .into_iter()
        .filter(|(action, _label, _changes)| action == "credential.expiry_changed")
        .map(|(_action, _label, changes)| changes)
        .collect();
    assert_eq!(expiry_moves.len(), 1, "{expiry_moves:?}");
    assert_eq!(
        expiry_moves[0]["expires_at"]["new"],
        "2027-03-01T12:00:00+00:00"
    );
    assert!(relayed.events().iter().any(|event| matches!(
        event,
        Event::Changed {
            change: Change::ExpiryChanged,
            by: None,
            ..
        }
    )));

    // A filing GitHub refuses is recorded against the token, and warns once.
    let refused = Usage::Refused("GitHub refused the request (403). The token needs Issues.");
    tracker.record(&target, refused).await;
    tracker.record(&target, refused).await;
    let failed = || async {
        notices(&harness.pool, operator_id)
            .await
            .into_iter()
            .filter(|(kind, _title)| kind == "credential.failed")
            .count()
    };
    assert_eq!(failed().await, 1);
    let refused_at = || async {
        let mut connection = harness.pool.get().await.expect("a connection");
        credentials::table
            .filter(credentials::name.eq("REPORTING_GITHUB_TOKEN"))
            .select(credentials::refused_at)
            .first::<Option<chrono::DateTime<Utc>>>(&mut connection)
            .await
            .expect("the row reads")
    };

    // The daily check reads the repository, which says nothing of the write a
    // filing was refused: the refusal stands, and nobody is told again.
    credentials
        .verify("REPORTING_GITHUB_TOKEN")
        .await
        .expect("the check runs");
    tracker.record(&target, refused).await;
    assert!(
        refused_at().await.is_some(),
        "a passing read does not clear it"
    );
    assert_eq!(failed().await, 1, "the same refusal is not news twice");

    // What GitHub said about a token since replaced is about nothing stored.
    let replaced = Target::new("acme/app", "github_pat_replaced_since").expect("a target");
    tracker.record(&replaced, Usage::Accepted).await;
    assert!(refused_at().await.is_some());

    // A filing GitHub accepts clears it.
    tracker.record(&target, Usage::Accepted).await;
    assert!(
        refused_at().await.is_none(),
        "a filing GitHub accepts clears the refusal"
    );
}
