//! What the framework promises when two requests arrive at the same instant.
//!
//! Every other suite in this directory is a linear narrative: one caller, one
//! step after another. This one runs the steps *together*, on a multi-threaded
//! runtime with real tasks against a real database, and asserts the property
//! that has to survive it. Each test takes a database of its own (see
//! `support::TestDatabase`), because a race is only observable in totals and a
//! total is only meaningful when nothing else writes to the table.
//!
//! Requires `DATABASE_URL`; without it each test logs a skip and passes. CI
//! always provides one.

mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anubis::jobs::{self, BoxError, Job, Worker};
use anubis::realtime::ChannelName;
use anubis::schema::{
    audit_events, dead_jobs, jobs as jobs_table, oauth_authorization_requests, oauth_device_codes,
    oauth_grants, organizations, resource_grants, role_grants, roles, sessions, team_memberships,
    teams, user_avatars, user_tokens, users, webhook_deliveries, webhook_endpoints,
};
use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE};
use axum::http::{Request, StatusCode};
use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use http_body_util::BodyExt;
use image::codecs::png::PngEncoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;
use uuid::Uuid;

use support::machines::{self, Fleet};
use support::oauth::{MetadataDocument, device_codes, mcp, poll, request_for_code};
use support::{
    Harness, PASSWORD, TestDatabase, invitation_token, register, role_id, send, session_token,
    sign_in, stream,
};

/// How many racers a test fires at once.
///
/// Small enough to stay inside the connection pool and finish in well under a
/// second, large enough that an unserialized write is overwhelmingly likely to
/// interleave rather than happening to line up.
const RACERS: usize = 8;

/// How long racers get to queue behind a lock a test is holding open.
///
/// Only used where a test blocks the handlers deliberately, to make an
/// otherwise scheduler-dependent race arrive together. It bounds nothing and
/// overshooting only costs the test its own time.
const QUEUING_WINDOW: Duration = Duration::from_millis(250);

// ---------------------------------------------------------------------------
// Migrations
// ---------------------------------------------------------------------------

/// Two processes booting together both apply migrations, and CI proved that
/// racing: concurrent `CREATE TABLE` of the same table fails one of them with a
/// unique violation on Postgres' own `pg_type` index. The advisory lock in
/// `anubis::db` orders them; this is the test that would have caught it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_migration_passes_serialize() {
    let Some(database) = TestDatabase::create_bare("concurrency_flow").await else {
        return;
    };

    let (first, second, third) = tokio::join!(
        anubis::db::run_pending_migrations(database.url()),
        anubis::db::run_pending_migrations(database.url()),
        anubis::db::run_pending_migrations(database.url()),
    );

    first.expect("the first migration pass must apply");
    second.expect("a concurrent migration pass must wait, not collide");
    third.expect("a concurrent migration pass must wait, not collide");
}

// ---------------------------------------------------------------------------
// Invitations
// ---------------------------------------------------------------------------

/// An invitation is a single-use credential, so two accounts presenting it at
/// the same instant must produce one member and one clean refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_invitation_admits_exactly_one_claimant() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let admin = register(&harness.router, "admin@example.com").await;
    let team_id = harness.bootstrapped_team(&admin).await;

    let editor = role_id(&harness.router, &admin, team_id, "editor").await;
    let invite =
        json!({ "email": "invitee@example.com", "team_id": team_id, "role_ids": [editor] });
    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/tenancy/invitations",
        Some(&invite),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let token = invitation_token(&harness.outbox, "invitee@example.com");

    let alpha = register(&harness.router, "alpha@example.com").await;
    let beta = register(&harness.router, "beta@example.com").await;

    let claim = json!({ "token": token });
    let (first, second) = tokio::join!(
        claim_invitation(&harness, &claim, alpha),
        claim_invitation(&harness, &claim, beta),
    );

    let mut outcomes = [first, second];
    outcomes.sort_unstable();
    assert_eq!(
        outcomes,
        [StatusCode::OK, StatusCode::BAD_REQUEST],
        "one claimant wins and the other is refused, not served or crashed",
    );

    let mut connection = harness.pool.get().await.expect("connection");
    let claimed: i64 = team_memberships::table
        .filter(team_memberships::team_id.eq(team_id))
        .filter(team_memberships::user_id.is_not_null())
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(claimed, 2, "the admin and exactly one claimant");

    let unclaimed: i64 = team_memberships::table
        .filter(team_memberships::team_id.eq(team_id))
        .filter(team_memberships::user_id.is_null())
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(
        unclaimed, 0,
        "the pre-created membership was adopted, not left"
    );
}

/// Sends one claim on its own task, so both are genuinely in flight together.
async fn claim_invitation(harness: &Harness, claim: &Value, cookie: String) -> StatusCode {
    let router = harness.router.clone();
    let claim = claim.clone();
    tokio::spawn(async move {
        let (status, _headers, _body) = send(
            &router,
            "POST",
            "/tenancy/invitations/claim",
            Some(&claim),
            Some(&cookie),
        )
        .await;
        status
    })
    .await
    .expect("the claim task must not panic")
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// Sessions are additive by design: signing in on a second device must not
/// disturb the first. Simultaneous sign-ins are the same property under load,
/// and each one has to come back with a token of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_logins_each_get_their_own_session() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let _registered = register(&harness.router, "many-devices@example.com").await;

    let credentials = json!({ "email": "many-devices@example.com", "password": PASSWORD });
    let mut logins = Vec::with_capacity(RACERS);
    for _device in 0..RACERS {
        let router = harness.router.clone();
        let credentials = credentials.clone();
        logins.push(tokio::spawn(async move {
            let (status, headers, body) =
                send(&router, "POST", "/auth/login", Some(&credentials), None).await;
            assert_eq!(status, StatusCode::OK, "body: {body}");
            session_token(&headers)
        }));
    }

    let mut tokens = BTreeSet::new();
    for login in logins {
        tokens.insert(login.await.expect("a login task must not panic"));
    }
    assert_eq!(tokens.len(), RACERS, "every sign-in gets its own token");

    let mut connection = harness.pool.get().await.expect("connection");
    let stored: i64 = sessions::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(
        stored,
        i64::try_from(RACERS).expect("the racer count fits") + 1,
        "one row per sign-in, plus the one registration created",
    );

    // Every token still opens its own session, so the sweep of expired rows
    // that runs on each sign-in never touched a live sibling.
    for token in &tokens {
        let (status, _headers, body) =
            send(&harness.router, "GET", "/auth/me", None, Some(token)).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
    }
}

// ---------------------------------------------------------------------------
// Attempt-limited codes
// ---------------------------------------------------------------------------

/// The attempts one sign-in code or one MFA challenge allows,
/// `user_token::MAX_TOKEN_ATTEMPTS`.
const CODE_ATTEMPTS: usize = 5;

/// How long a test waits for its racers to queue behind a lock it holds.
///
/// A deadline rather than a sleep: the wait ends the moment they have queued,
/// and only a test that would never pass waits this long. Generous, because a
/// shared machine under other builds can take seconds to run eight requests as
/// far as a lock.
const QUEUE_DEADLINE: Duration = Duration::from_mins(1);

/// A connection onto the test's database of its own, outside the harness's
/// pool, for the test's blocker and its watcher.
///
/// Every racer holds one of the pool's connections while it waits, and the
/// pool is sized to the machine, four connections a core. Taken from it, the
/// blocker and the watcher leave a small machine's racers waiting for a
/// connection rather than for the lock, which `pg_stat_activity` never shows:
/// on a two-core runner, two of eight never reached the lock.
async fn own_connection(database: &TestDatabase) -> AsyncPgConnection {
    AsyncPgConnection::establish(database.url())
        .await
        .expect("the test database is reachable")
}

/// Makes room in the harness's pool for every racer at once, however few
/// cores the machine has.
fn room_for_racers(harness: &Harness) {
    let size = harness.pool.status().max_size;
    harness.pool.resize(size.max(RACERS));
}

/// Waits until `count` connections to the test's database wait on a lock,
/// asking through `watcher`.
///
/// Read from `pg_stat_activity`, so the test knows its racers are queued
/// rather than hoping they are.
async fn until_waiting_on_a_lock(watcher: &mut AsyncPgConnection, count: usize) {
    let expected = i64::try_from(count).expect("a racer count fits");
    let deadline = tokio::time::Instant::now() + QUEUE_DEADLINE;
    loop {
        let waiting: i64 = diesel::select(diesel::dsl::sql::<diesel::sql_types::BigInt>(
            "(SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock')",
        ))
        .get_result(watcher)
        .await
        .expect("pg_stat_activity is readable");
        if waiting >= expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {waiting} of {expected} racers queued behind the lock",
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The attempt-limited token `purpose` names for the account `email`.
async fn attempt_limited_token(harness: &Harness, email: &str, purpose: &str) -> Uuid {
    let mut connection = harness.pool.get().await.expect("connection");
    user_tokens::table
        .inner_join(users::table)
        .filter(users::email.eq(email))
        .filter(user_tokens::purpose.eq(purpose))
        .select(user_tokens::id)
        .first(&mut connection)
        .await
        .expect("the token was issued")
}

/// Sends `body` to `path` from a task of its own, answering its status and body.
fn guess(harness: &Harness, path: &'static str, body: Value) -> JoinHandle<(StatusCode, Value)> {
    let router = harness.router.clone();
    tokio::spawn(async move {
        let (status, _headers, answer) = send(&router, "POST", path, Some(&body), None).await;
        (status, answer)
    })
}

/// Guesses at one sign-in code sent together are checked one at a time, and
/// never past the code's limit: with one attempt left, eight right guesses
/// arriving at once are checked once, so one signs in and the other seven find
/// the code spent. A count read before it is raised lets every guess past it,
/// and then all eight are checked and all eight sign in with one single-use
/// code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn guesses_at_a_sign_in_code_sent_together_are_checked_no_more_than_its_limit() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let email = "guessed-code@example.com";
    let _cookie = register(&harness.router, email).await;
    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/auth/email-code/request",
        Some(&json!({ "email": email })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {body}");
    let sent = harness
        .outbox
        .emails()
        .into_iter()
        .find(|sent| sent.to == email && sent.subject.contains("sign-in code"))
        .expect("the code was mailed");
    let (_before, rest) = sent
        .text_body
        .split_once("code is ")
        .expect("the email carries the code");
    let code = rest
        .split_whitespace()
        .next()
        .expect("the code ends at whitespace")
        .to_owned();
    let wrong = if code == "000000" { "111111" } else { "000000" };
    let token = attempt_limited_token(&harness, email, "email_sign_in").await;

    // Every attempt but the last, spent one after another.
    for _spent in 1..CODE_ATTEMPTS {
        let (status, _headers, body) = send(
            &harness.router,
            "POST",
            "/auth/email-code/verify",
            Some(&json!({ "email": email, "code": wrong })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    }

    // Then the right code, eight times at once, every guess queued behind a
    // lock this test holds on the code's row so all eight are in flight
    // together when it lets go.
    room_for_racers(&harness);
    let mut watcher = own_connection(&database).await;
    let mut blocker = own_connection(&database).await;
    let guesses = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            user_tokens::table
                .find(token)
                .select(user_tokens::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;

            let guesses: Vec<_> = (0..RACERS)
                .map(|_racer| {
                    guess(
                        &harness,
                        "/auth/email-code/verify",
                        json!({ "email": email, "code": code }),
                    )
                })
                .collect();
            until_waiting_on_a_lock(&mut watcher, RACERS).await;
            Ok(guesses)
        })
        .await
        .expect("holding the code's row must succeed");
    drop(blocker);

    let mut signed_in = 0;
    for guess in guesses {
        let (status, body) = guess.await.expect("a guess must not panic");
        match status {
            StatusCode::OK => signed_in += 1,
            StatusCode::UNAUTHORIZED => {}
            other => panic!("an unexpected answer, {other}: {body}"),
        }
    }
    assert_eq!(
        signed_in, 1,
        "the code's last attempt checks one guess, however many arrive together",
    );

    let mut connection = harness.pool.get().await.expect("connection");
    let left: i64 = user_tokens::table
        .find(token)
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(left, 0, "the code is spent");
}

/// Wrong codes sent together against one MFA challenge are checked no more
/// than the challenge allows: exactly its limit answer that the code did not
/// match, and every guess past it finds the challenge spent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn guesses_at_an_mfa_challenge_sent_together_are_checked_no_more_than_its_limit() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let email = "guessed-challenge@example.com";
    let cookie = register(&harness.router, email).await;
    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/auth/mfa/totp/setup",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let secret = body["secret"].as_str().expect("a secret").to_owned();
    let now = u64::try_from(chrono::Utc::now().timestamp()).expect("a sane clock");
    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/auth/mfa/totp/confirm",
        Some(&json!({ "code": anubis::auth::totp::code_at(&secret, now).expect("a code") })),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/auth/login",
        Some(&json!({ "email": email, "password": PASSWORD })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let challenge = body["mfa_token"]
        .as_str()
        .expect("the sign-in asks for a second factor")
        .to_owned();
    // A code no step the challenge would accept, now or a minute either side,
    // produces.
    let wrong = (0..1_000_000)
        .map(|candidate| format!("{candidate:06}"))
        .find(|candidate| {
            (0..=4).all(|step| {
                anubis::auth::totp::code_at(&secret, now - 60 + step * 30).as_ref()
                    != Some(candidate)
            })
        })
        .expect("a wrong code exists");
    let token = attempt_limited_token(&harness, email, "mfa_challenge").await;

    room_for_racers(&harness);
    let mut watcher = own_connection(&database).await;
    let mut blocker = own_connection(&database).await;
    let guesses = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            user_tokens::table
                .find(token)
                .select(user_tokens::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;

            let guesses: Vec<_> = (0..RACERS)
                .map(|_racer| {
                    guess(
                        &harness,
                        "/auth/mfa/verify",
                        json!({ "mfa_token": challenge, "code": wrong }),
                    )
                })
                .collect();
            until_waiting_on_a_lock(&mut watcher, RACERS).await;
            Ok(guesses)
        })
        .await
        .expect("holding the challenge's row must succeed");
    drop(blocker);

    let mut checked = 0;
    let mut spent = 0;
    for guess in guesses {
        let (status, body) = guess.await.expect("a guess must not panic");
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
        let message = body["message"].as_str().unwrap_or_default();
        if message.contains("didn't match") {
            checked += 1;
        } else if message.contains("expired") {
            spent += 1;
        } else {
            panic!("an unexpected answer: {body}");
        }
    }
    assert_eq!(
        checked, CODE_ATTEMPTS,
        "exactly the challenge's attempts were checked, however many guesses arrived together",
    );
    assert_eq!(spent, RACERS - CODE_ATTEMPTS);
}

// ---------------------------------------------------------------------------
// Avatars
// ---------------------------------------------------------------------------

/// The avatar table holds one row per user, written through an upsert. Two
/// uploads landing together must leave one row whose bytes and `ETag` came
/// from the same upload, and neither may fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_avatar_uploads_leave_one_consistent_row() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let cookie = register(&harness.router, "poser@example.com").await;

    // Two distinguishable sources, so the stored bytes name their upload.
    let square = png_bytes(&image::DynamicImage::new_rgb8(300, 300));
    let landscape = png_bytes(&image::DynamicImage::new_rgb8(640, 200));

    let (first, second) = tokio::join!(
        upload_avatar(&harness, &cookie, square),
        upload_avatar(&harness, &cookie, landscape),
    );
    assert_eq!(
        first,
        StatusCode::OK,
        "an upsert race is not a server error"
    );
    assert_eq!(
        second,
        StatusCode::OK,
        "an upsert race is not a server error"
    );

    let mut connection = harness.pool.get().await.expect("connection");
    let rows: Vec<(Vec<u8>, String)> = user_avatars::table
        .select((user_avatars::image, user_avatars::etag))
        .load(&mut connection)
        .await
        .expect("the avatar query must run");
    assert_eq!(rows.len(), 1, "one user, one avatar row");

    let (stored, etag) = rows.into_iter().next().expect("one row");
    let decoded = image::load_from_memory(&stored).expect("the stored avatar must decode");
    assert!(
        decoded.width() == 300 || decoded.width() == 200,
        "the stored image is one upload's output, not a blend: {}x{}",
        decoded.width(),
        decoded.height(),
    );

    // The one property an interleaved upsert would break: the `ETag` a browser
    // caches against has to be the digest of the bytes stored beside it.
    let served = serve_avatar(&harness, &cookie).await;
    assert_eq!(served, stored, "the served bytes are the stored bytes");
    assert!(!etag.is_empty(), "a stored avatar always carries its ETag");
}

/// Uploads one image on its own task and answers with the status.
async fn upload_avatar(harness: &Harness, cookie: &str, image: Vec<u8>) -> StatusCode {
    let router = harness.router.clone();
    let cookie = cookie.to_owned();
    tokio::spawn(async move {
        let request = Request::builder()
            .method("POST")
            .uri("/auth/profile/avatar")
            .header(COOKIE, format!("anubis_session={cookie}"))
            .header(CONTENT_TYPE, "image/png")
            .body(Body::from(image))
            .expect("request must build");
        router
            .oneshot(request)
            .await
            .expect("the upload must complete")
            .status()
    })
    .await
    .expect("the upload task must not panic")
}

/// Reads the avatar back through its public URL.
async fn serve_avatar(harness: &Harness, cookie: &str) -> Vec<u8> {
    let (status, _headers, body) =
        send(&harness.router, "GET", "/auth/me", None, Some(cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let user_id = body["user"]["id"]
        .as_str()
        .expect("the profile names the user");

    let request = Request::builder()
        .uri(format!("/users/{user_id}/avatar"))
        .body(Body::empty())
        .expect("request must build");
    let response = harness
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("the avatar request must complete");
    assert_eq!(response.status(), StatusCode::OK);

    response
        .into_body()
        .collect()
        .await
        .expect("body must collect")
        .to_bytes()
        .to_vec()
}

fn png_bytes(image: &image::DynamicImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    image
        .write_with_encoder(PngEncoder::new(&mut bytes))
        .expect("encoding the fixture must succeed");
    bytes
}

// ---------------------------------------------------------------------------
// The job queue
// ---------------------------------------------------------------------------

/// The queue's whole claim story, and the reason it selects `FOR UPDATE SKIP
/// LOCKED`: any number of workers draw from one table without two of them
/// taking the same row.
#[derive(Serialize, Deserialize)]
struct Count {
    ticket: usize,
}

impl Job for Count {
    const KIND: &'static str = "concurrency_flow_count";
    const QUEUE: &'static str = "concurrency_flow";
}

/// Enough work that both workers get some of it, few enough to drain fast.
const TICKETS: usize = 24;

/// Two workers on one queue: delivery is at-least-once, so the assertion is
/// that nothing is *lost* and nothing is buried, and that the observed
/// executions do not exceed what at-least-once explains.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_workers_lose_no_job_and_bury_none() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let pool = database.pool().await;

    let mut connection = pool.get().await.expect("connection");
    for ticket in 0..TICKETS {
        jobs::enqueue(&mut connection, &Count { ticket })
            .await
            .expect("enqueue must succeed");
    }
    drop(connection);

    let ran: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let (stop, stopped) = tokio::sync::watch::channel(());

    let mut workers = Vec::new();
    for _worker in 0..2 {
        let ran = Arc::clone(&ran);
        let worker = Worker::builder(pool.clone())
            .poll_interval(Duration::from_millis(20))
            .register(move |job: Count| {
                let ran = Arc::clone(&ran);
                async move {
                    ran.lock()
                        .expect("the ledger lock is never poisoned")
                        .push(job.ticket);
                    Ok::<(), BoxError>(())
                }
            })
            .build();

        let mut signal = stopped.clone();
        workers.push(tokio::spawn(worker.run(async move {
            let _stopped = signal.changed().await;
        })));
    }

    // Both workers drain the queue; the deadline only bounds a failure.
    let drained = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if ran.lock().expect("the ledger lock is never poisoned").len() >= TICKETS {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let _stopping = stop.send(());
    for worker in workers {
        worker.await.expect("a worker must not panic");
    }
    drained.expect("two workers must drain the queue");

    let observed = ran
        .lock()
        .expect("the ledger lock is never poisoned")
        .clone();
    let distinct: BTreeSet<usize> = observed.iter().copied().collect();
    assert_eq!(distinct.len(), TICKETS, "no job was lost: every ticket ran");
    assert_eq!(
        observed.len(),
        TICKETS,
        "no job ran twice at this scale; at-least-once allows it only when a \
         lease expires under a running handler, which none of these do",
    );

    let mut connection = pool.get().await.expect("connection");
    let left: i64 = jobs_table::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(left, 0, "a completed job is deleted, not left claimed");

    let buried: i64 = dead_jobs::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(buried, 0, "nothing failed, so nothing is dead-lettered");
}

// ---------------------------------------------------------------------------
// The last-admin invariant
// ---------------------------------------------------------------------------

/// The race the `409` exists for. Two admins demoting each other at the same
/// instant each read the other as the admin that remains; without ordering,
/// both writes commit and the team is left with nobody who can administer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_demotions_keep_a_team_administrable() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let first = register(&harness.router, "first-admin@example.com").await;
    let team_id = harness.bootstrapped_team(&first).await;
    let second = register(&harness.router, "second-admin@example.com").await;

    let administrator = role_id(&harness.router, &first, team_id, "admin").await;
    let invite = json!({
        "email": "second-admin@example.com",
        "team_id": team_id,
        "role_ids": [administrator],
    });
    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/tenancy/invitations",
        Some(&invite),
        Some(&first),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let token = invitation_token(&harness.outbox, "second-admin@example.com");
    let (status, _headers, body) = send(
        &harness.router,
        "POST",
        "/tenancy/invitations/claim",
        Some(&json!({ "token": token })),
        Some(&second),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let memberships = admin_memberships(&harness, &first, team_id).await;
    assert_eq!(memberships.len(), 2, "two claimed admins before the race");
    let (first_membership, second_membership) = (memberships[0], memberships[1]);

    // Each demotes the other, and both are made to arrive together: a third
    // connection holds the very lock the handlers take first, the team's
    // organization, so both get past their guards, both queue behind it, and
    // neither can win by being scheduled first. Without that, the scheduler
    // usually runs one request to completion, the other's guard finds it is no
    // longer an admin, and the race the invariant exists for is never run.
    let editor = role_id(&harness.router, &first, team_id, "editor").await;
    let demote = json!({ "role_ids": [editor] });
    let organization_id: Uuid = {
        let mut connection = harness.pool.get().await.expect("connection");
        teams::table
            .find(team_id)
            .select(teams::organization_id)
            .first(&mut connection)
            .await
            .expect("the team has an organization")
    };
    let mut blocker = harness.pool.get().await.expect("connection");
    let racing = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            organizations::table
                .find(organization_id)
                .select(organizations::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;

            let one = demote_member(&harness, &first, team_id, second_membership, &demote);
            let other = demote_member(&harness, &second, team_id, first_membership, &demote);
            // Long enough for both requests to authenticate, resolve their
            // membership, and reach the lock. Overshooting only costs time.
            tokio::time::sleep(QUEUING_WINDOW).await;
            Ok((one, other))
        })
        .await
        .expect("holding the team lock must succeed");
    drop(blocker);

    let (one, other) = racing;
    let outcomes = [
        one.await.expect("the demotion task must not panic"),
        other.await.expect("the demotion task must not panic"),
    ];
    let accepted = outcomes.iter().filter(|status| status.is_success()).count();
    assert_eq!(accepted, 1, "exactly one demotion lands: {outcomes:?}");

    // The loser is refused either way. Its standing is read again once it
    // holds the lock, so it finds itself demoted and answers `403`; `409` is
    // what the invariant answers had it still been an administrator there.
    // Either is a refusal; being served is not.
    let refused = outcomes
        .iter()
        .find(|status| !status.is_success())
        .expect("one demotion is refused");
    assert!(
        matches!(*refused, StatusCode::CONFLICT | StatusCode::FORBIDDEN),
        "the losing demotion is refused, not served: {refused}",
    );

    let mut connection = harness.pool.get().await.expect("connection");
    let admins: i64 = role_grants::table
        .inner_join(roles::table)
        .filter(role_grants::team_id.eq(team_id))
        .filter(role_grants::resource_id.is_null())
        .filter(roles::key.eq(anubis::tenancy::ADMIN_ROLE))
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(admins, 1, "the team is never left without an admin");
}

/// The claimed admin memberships of a team, in a stable order.
async fn admin_memberships(harness: &Harness, cookie: &str, team_id: Uuid) -> Vec<Uuid> {
    let path = format!("/tenancy/teams/{team_id}/members");
    let (status, _headers, body) = send(&harness.router, "GET", &path, None, Some(cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let mut ids: Vec<Uuid> = body["members"]
        .as_array()
        .expect("the roster is an array")
        .iter()
        .filter(|member| member["pending"] != json!(true))
        .map(|member| {
            member["membership_id"]
                .as_str()
                .expect("a roster row names its membership")
                .parse()
                .expect("a membership id is a UUID")
        })
        .collect();
    ids.sort_unstable();
    ids
}

/// Starts a role replacement on its own task, without waiting for it.
fn demote_member(
    harness: &Harness,
    cookie: &str,
    team_id: Uuid,
    membership_id: Uuid,
    roles: &Value,
) -> JoinHandle<StatusCode> {
    let router = harness.router.clone();
    let cookie = cookie.to_owned();
    let roles = roles.clone();
    tokio::spawn(async move {
        let path = format!("/tenancy/teams/{team_id}/members/{membership_id}");
        let (status, _headers, _body) =
            send(&router, "PATCH", &path, Some(&roles), Some(&cookie)).await;
        status
    })
}

// ---------------------------------------------------------------------------
// Runtime roles
// ---------------------------------------------------------------------------

/// Two administrators of one organization, and the organization's role ids.
struct TwoAdministrators {
    harness: Harness,
    first: String,
    second: String,
    organization: Uuid,
    team: Uuid,
}

impl TwoAdministrators {
    async fn open(database: &TestDatabase) -> Self {
        let harness = Harness::boot(database).await;
        let first = register(&harness.router, "first-role-admin@example.com").await;
        let team = harness.bootstrapped_team(&first).await;
        let organization: Uuid = {
            let mut connection = harness.pool.get().await.expect("connection");
            teams::table
                .find(team)
                .select(teams::organization_id)
                .first(&mut connection)
                .await
                .expect("the team has an organization")
        };
        let second = register(&harness.router, "second-role-admin@example.com").await;
        let administrator = role_id(&harness.router, &first, team, "admin").await;
        let invite = json!({
            "email": "second-role-admin@example.com",
            "organization_id": organization,
            "role_ids": [administrator],
        });
        let (status, _headers, body) = send(
            &harness.router,
            "POST",
            "/tenancy/invitations",
            Some(&invite),
            Some(&first),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "body: {body}");
        let token = invitation_token(&harness.outbox, "second-role-admin@example.com");
        let claimed = claim_invitation(&harness, &json!({ "token": token }), second.clone()).await;
        assert_eq!(claimed, StatusCode::OK);

        Self {
            harness,
            first,
            second,
            organization,
            team,
        }
    }

    /// Runs two requests that both reach the organization lock before either
    /// holds it, so neither wins by being scheduled first.
    async fn race(
        &self,
        one: (&str, String, Value, &str),
        other: (&str, String, Value, &str),
    ) -> (StatusCode, StatusCode) {
        let mut blocker = self.harness.pool.get().await.expect("connection");
        let racing = blocker
            .transaction::<_, diesel::result::Error, _>(async |transaction| {
                organizations::table
                    .find(self.organization)
                    .select(organizations::id)
                    .for_update()
                    .first::<Uuid>(transaction)
                    .await?;
                let one = self.spawn(one);
                let other = self.spawn(other);
                tokio::time::sleep(QUEUING_WINDOW).await;
                Ok((one, other))
            })
            .await
            .expect("holding the organization lock must succeed");
        drop(blocker);

        let (one, other) = racing;
        (
            one.await.expect("the request task must not panic"),
            other.await.expect("the request task must not panic"),
        )
    }

    fn spawn(
        &self,
        (method, path, body, cookie): (&str, String, Value, &str),
    ) -> JoinHandle<StatusCode> {
        let router = self.harness.router.clone();
        let method = method.to_owned();
        let cookie = cookie.to_owned();
        tokio::spawn(async move {
            let (status, _headers, _body) =
                send(&router, &method, &path, Some(&body), Some(&cookie)).await;
            status
        })
    }

    /// The organization's roles as `(id, position, permissions)`, highest first.
    async fn ladder(&self) -> Vec<(Uuid, i64, Value)> {
        let path = format!("/tenancy/organizations/{}/roles", self.organization);
        let (status, _headers, body) =
            send(&self.harness.router, "GET", &path, None, Some(&self.first)).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        body["roles"]
            .as_array()
            .expect("the listing carries roles")
            .iter()
            .map(|role| {
                (
                    role["id"]
                        .as_str()
                        .expect("a role id is a string")
                        .parse()
                        .expect("a role id is a UUID"),
                    role["position"].as_i64().expect("a position is a number"),
                    role["permissions"].clone(),
                )
            })
            .collect()
    }
}

/// Two reorders at the same instant are ordered by the organization lock, so
/// the ladder ends as one of them asked, whole and dense, never a mix that
/// ties two roles on one rung.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_reorders_leave_one_whole_ladder() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let court = TwoAdministrators::open(&database).await;
    let editor = role_id(&court.harness.router, &court.first, court.team, "editor").await;
    let billing = role_id(&court.harness.router, &court.first, court.team, "billing").await;

    let path = format!("/tenancy/organizations/{}/role-order", court.organization);
    let (one, other) = court
        .race(
            (
                "PUT",
                path.clone(),
                json!({ "role_ids": [editor, billing] }),
                &court.first,
            ),
            (
                "PUT",
                path,
                json!({ "role_ids": [billing, editor] }),
                &court.second,
            ),
        )
        .await;
    assert_eq!((one, other), (StatusCode::OK, StatusCode::OK));

    let positions: Vec<i64> = court
        .ladder()
        .await
        .into_iter()
        .map(|(_id, position, _permissions)| position)
        .collect();
    assert_eq!(
        positions,
        [3, 2, 1, 0],
        "one dense ladder, whichever landed last"
    );
}

/// Two edits of one role at the same instant each replace the whole set, so
/// the role ends exactly as one of them asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_edits_of_one_role_land_whole() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let court = TwoAdministrators::open(&database).await;
    let editor = role_id(&court.harness.router, &court.first, court.team, "editor").await;

    let path = format!(
        "/tenancy/organizations/{}/roles/{editor}",
        court.organization
    );
    let reading = json!({ "permissions": ["Team.read"] });
    let writing = json!({ "permissions": ["Team.create", "Team.update"] });
    let (one, other) = court
        .race(
            ("PATCH", path.clone(), reading, &court.first),
            ("PATCH", path, writing, &court.second),
        )
        .await;
    assert_eq!((one, other), (StatusCode::OK, StatusCode::OK));

    let landed = court
        .ladder()
        .await
        .into_iter()
        .find(|(id, _position, _permissions)| *id == editor)
        .map(|(_id, _position, permissions)| permissions)
        .expect("the role still exists");
    assert!(
        landed == json!(["Team.read"]) || landed == json!(["Team.create", "Team.update"]),
        "one edit or the other, never a merge: {landed}",
    );
}

/// A role deleted while somebody is being granted it leaves no grant behind,
/// whichever request the organization lock lets through first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_role_deleted_while_granted_leaves_no_grant() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let court = TwoAdministrators::open(&database).await;
    let editor = role_id(&court.harness.router, &court.first, court.team, "editor").await;

    let invite = json!({ "email": "role-target@example.com", "team_id": court.team });
    let (status, _headers, body) = send(
        &court.harness.router,
        "POST",
        "/tenancy/invitations",
        Some(&invite),
        Some(&court.first),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let roster = format!("/tenancy/teams/{}/members", court.team);
    let (status, _headers, body) = send(
        &court.harness.router,
        "GET",
        &roster,
        None,
        Some(&court.first),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let target = body["members"]
        .as_array()
        .expect("the roster is an array")
        .iter()
        .find(|member| member["pending"] == json!(true))
        .and_then(|member| member["membership_id"].as_str())
        .expect("the invitation holds a place")
        .to_owned();

    let (deleted, granted) = court
        .race(
            (
                "DELETE",
                format!(
                    "/tenancy/organizations/{}/roles/{editor}",
                    court.organization
                ),
                json!({}),
                &court.first,
            ),
            (
                "PATCH",
                format!("/tenancy/teams/{}/members/{target}", court.team),
                json!({ "role_ids": [editor] }),
                &court.first,
            ),
        )
        .await;
    assert_eq!(deleted, StatusCode::NO_CONTENT);
    assert!(
        matches!(granted, StatusCode::OK | StatusCode::NOT_FOUND),
        "the grant lands before the delete or finds the role gone: {granted}",
    );

    let mut connection = court.harness.pool.get().await.expect("connection");
    let left: i64 = role_grants::table
        .filter(role_grants::role_id.eq(editor))
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(left, 0, "a deleted role is held by nobody");
}

/// A role deleted while an invitation offering it is claimed leaves no grant
/// behind: the claim takes the organization lock every role change takes, so
/// it lands wholly before the delete (whose cascade then removes the grant)
/// or wholly after it (and finds the role no longer offered), never as a
/// foreign key failure or a deadlock between the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_role_deleted_while_its_invitation_is_claimed_leaves_no_grant() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let court = TwoAdministrators::open(&database).await;
    let editor = role_id(&court.harness.router, &court.first, court.team, "editor").await;

    let invite = json!({
        "email": "claimant@example.com",
        "organization_id": court.organization,
        "role_ids": [editor],
    });
    let (status, _headers, body) = send(
        &court.harness.router,
        "POST",
        "/tenancy/invitations",
        Some(&invite),
        Some(&court.first),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    let token = invitation_token(&court.harness.outbox, "claimant@example.com");
    let claimant = register(&court.harness.router, "claimant@example.com").await;

    let (deleted, claimed) = court
        .race(
            (
                "DELETE",
                format!(
                    "/tenancy/organizations/{}/roles/{editor}",
                    court.organization
                ),
                json!({}),
                &court.first,
            ),
            (
                "POST",
                "/tenancy/invitations/claim".to_owned(),
                json!({ "token": token }),
                &claimant,
            ),
        )
        .await;
    assert_eq!(deleted, StatusCode::NO_CONTENT);
    assert_eq!(
        claimed,
        StatusCode::OK,
        "the claim succeeds either way, with the role or without it",
    );

    let mut connection = court.harness.pool.get().await.expect("connection");
    let left: i64 = role_grants::table
        .filter(role_grants::role_id.eq(editor))
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(left, 0, "a deleted role is held by nobody");
}

/// An account outside an organization is turned away before an invitation
/// takes the organization's lock, so nobody can queue an organization's role
/// and membership changes behind requests it was never going to accept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outsiders_invitation_never_waits_on_the_organization_lock() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let court = TwoAdministrators::open(&database).await;
    let outsider = register(&court.harness.router, "outsider@example.com").await;

    let mut blocker = court.harness.pool.get().await.expect("connection");
    let answered = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            organizations::table
                .find(court.organization)
                .select(organizations::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;
            let invite = json!({ "email": "anyone@example.com", "team_id": court.team });
            let request = send(
                &court.harness.router,
                "POST",
                "/tenancy/invitations",
                Some(&invite),
                Some(&outsider),
            );
            Ok(tokio::time::timeout(Duration::from_secs(5), request).await)
        })
        .await
        .expect("holding the organization lock must succeed");

    let (status, _headers, _body) =
        answered.expect("the outsider is answered while the lock is still held");
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// Realtime channels
// ---------------------------------------------------------------------------

/// Streams opening and closing while events publish underneath them. Nothing
/// may deadlock, a stream that stays open hears every event on its channel in
/// order, and no stream ever hears a channel it was not given: the churning
/// streams carry only their own, and the steady one only its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_churn_without_deadlocking_or_leaking_across_channels() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let listener = register(&harness.router, "listener@example.com").await;
    let bystander = register(&harness.router, "bystander@example.com").await;
    let listener_id = signed_in_user(&harness, &listener).await;
    let bystander_id = signed_in_user(&harness, &bystander).await;

    let mine = ChannelName::user(listener_id, "inbox").to_string();
    let theirs = ChannelName::user(bystander_id, "inbox").to_string();

    let mut attentive = stream::connect(
        &harness.router,
        &stream::path(&[&mine], &[]),
        &listener,
        None,
    )
    .await;
    let _live = attentive.opening().await;

    // The bystander's streams open, read a little, and close again, over and
    // over, on other tasks, while events publish to both channels.
    let mut churners = Vec::with_capacity(RACERS);
    for _churner in 0..RACERS {
        let router = harness.router.clone();
        let cookie = bystander.clone();
        let path = stream::path(&[&theirs], &[]);
        let theirs = theirs.clone();
        churners.push(tokio::spawn(async move {
            for _round in 0..RACERS {
                let mut churning = stream::connect(&router, &path, &cookie, None).await;
                let opening = churning.opening().await;
                for frame in &opening.frames {
                    assert_eq!(frame.channel(), theirs, "a stream heard another channel");
                }
            }
        }));
    }

    for round in 0..RACERS * RACERS {
        harness
            .channels
            .publish(
                &mine.parse().expect("a channel"),
                "tick",
                json!({ "round": round }),
            )
            .await
            .expect("publishing must succeed");
        harness
            .channels
            .publish(
                &theirs.parse().expect("a channel"),
                "tick",
                json!({ "round": round }),
            )
            .await
            .expect("publishing must succeed");
    }
    for churner in churners {
        churner.await.expect("a churning stream must not panic");
    }

    // The steady stream heard its own channel's rounds, in order and complete,
    // and nothing else.
    for round in 0..RACERS * RACERS {
        let event = attentive.next().await;
        assert_eq!(event.kind(), "event", "{event:?}");
        assert_eq!(event.channel(), mine, "{event:?}");
        assert_eq!(event.frame["payload"]["round"], json!(round), "{event:?}");
    }
    assert!(
        attentive.stays_quiet(Duration::from_millis(200)).await,
        "the steady stream heard something that was never its own",
    );
}

/// The id of the account behind a session cookie.
async fn signed_in_user(harness: &Harness, cookie: &str) -> Uuid {
    let (status, _headers, body) =
        send(&harness.router, "GET", "/auth/me", None, Some(cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    body["user"]["id"]
        .as_str()
        .expect("the profile names the user")
        .parse()
        .expect("a user id is a UUID")
}

// ---------------------------------------------------------------------------
// Outgoing webhooks
// ---------------------------------------------------------------------------

/// Emission rides the caller's own connection precisely so a delivery exists
/// exactly when the write that caused it committed. Racing writers, half of
/// them rolling back, is what proves it: the deliveries and their jobs must
/// count the commits and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_emissions_deliver_exactly_the_committed_writes() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let harness = Harness::boot(&database).await;

    let admin = register(&harness.router, "publisher@example.com").await;
    let team_id = harness.bootstrapped_team(&admin).await;

    let mut connection = harness.pool.get().await.expect("connection");
    diesel::insert_into(webhook_endpoints::table)
        .values((
            webhook_endpoints::team_id.eq(team_id),
            webhook_endpoints::url.eq("https://example.com/hooks"),
            webhook_endpoints::event_types.eq(vec!["project.created".to_owned()]),
            webhook_endpoints::secret.eq("sealed-by-this-test"),
        ))
        .execute(&mut connection)
        .await
        .expect("the endpoint must insert");
    drop(connection);

    // Even writers commit, odd writers roll back.
    let mut writers = Vec::with_capacity(RACERS);
    for write in 0..RACERS {
        let pool = harness.pool.clone();
        writers.push(tokio::spawn(async move {
            let mut connection = pool.get().await.expect("connection");
            connection
                .transaction::<(), diesel::result::Error, _>(async |transaction| {
                    anubis::webhooks::emit(
                        transaction,
                        team_id,
                        "project.created",
                        &json!({ "write": write }),
                    )
                    .await?;
                    if write % 2 == 0 {
                        Ok(())
                    } else {
                        Err(diesel::result::Error::RollbackTransaction)
                    }
                })
                .await
        }));
    }
    for writer in writers {
        let _outcome = writer.await.expect("a writer must not panic");
    }

    let committed = i64::try_from(RACERS / 2).expect("the racer count fits");
    let mut connection = harness.pool.get().await.expect("connection");

    let payloads: Vec<Value> = webhook_deliveries::table
        .select(webhook_deliveries::payload)
        .load(&mut connection)
        .await
        .expect("the delivery query must run");
    assert_eq!(
        i64::try_from(payloads.len()).expect("the delivery count fits"),
        committed,
        "one delivery per committed write, and none for a rolled-back one",
    );
    for payload in &payloads {
        let write = payload["write"]
            .as_u64()
            .expect("the payload names its write");
        assert_eq!(
            write % 2,
            0,
            "a rolled-back write left a delivery: {payload}"
        );
    }

    let queued: i64 = jobs_table::table
        .filter(jobs_table::queue.eq(anubis::webhooks::QUEUE))
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(queued, committed, "one delivery job per delivery row");
}

// ---------------------------------------------------------------------------
// The device grant
// ---------------------------------------------------------------------------

/// Polls the token endpoint with a device code on a task of its own.
fn spawn_poll(
    harness: &Harness,
    client_id: &str,
    device_code: &str,
) -> JoinHandle<(StatusCode, Value)> {
    let router = harness.router.clone();
    let client_id = client_id.to_owned();
    let device_code = device_code.to_owned();
    tokio::spawn(async move { poll(&router, &client_id, &device_code).await })
}

/// A program polling with several requests at once after the person approved
/// gets one token set. A device code is exchanged once, and the polls behind
/// it find it spent, which is how a copied device code looks, so the grant
/// those tokens came from ends and the arrival is recorded once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn polls_racing_after_an_approval_mint_one_token_set() {
    let Some(database) = TestDatabase::create("concurrency_device_polls").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let cookie = register(&harness.router, "device-polls@example.com").await;
    let program = MetadataDocument::serve_device("Server agent");
    let codes = device_codes(&harness.router, &program.client_id, "").await;
    let request_id = request_for_code(&harness.router, &cookie, &codes.user_code).await;
    support::oauth::decide(&harness.router, &cookie, &request_id, true).await;

    // Every poll queues behind the row lock the handlers take, so all of them
    // are in flight before any one decides.
    let mut blocker = harness.pool.get().await.expect("connection");
    let racers = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            oauth_device_codes::table
                .select(oauth_device_codes::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;
            let racers: Vec<_> = (0..RACERS)
                .map(|_racer| spawn_poll(&harness, &program.client_id, &codes.device_code))
                .collect();
            tokio::time::sleep(QUEUING_WINDOW).await;
            Ok(racers)
        })
        .await
        .expect("holding the device code lock must succeed");
    drop(blocker);

    let mut answers = Vec::new();
    for racer in racers {
        answers.push(racer.await.expect("the poll task must not panic"));
    }
    let exchanged: Vec<&Value> = answers
        .iter()
        .filter(|(status, _body)| *status == StatusCode::OK)
        .map(|(_status, body)| body)
        .collect();
    assert_eq!(exchanged.len(), 1, "one token set is minted: {answers:?}");
    assert!(
        answers
            .iter()
            .filter(|(status, _body)| *status != StatusCode::OK)
            .all(|(_status, body)| body["error"] == "invalid_grant"),
        "every other poll is refused: {answers:?}",
    );

    let access_token = exchanged[0]["access_token"]
        .as_str()
        .expect("an access token");
    let (status, _headers, _answer) = mcp(
        &harness.router,
        Some(access_token),
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "whoami", "arguments": {}}}),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the spent code's arrival ended the grant"
    );
    let mut connection = harness.pool.get().await.expect("connection");
    let reused: i64 = audit_events::table
        .filter(audit_events::action.eq(anubis::audit::OAUTH_DEVICE_CODE_REUSED))
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    assert_eq!(reused, 1, "the revocation is recorded once");
}

/// Two browsers signed in to one account entered one user code and decided at
/// the same instant, one approving and one denying. The request they share is
/// consumed once, so exactly one decision lands on the device and the program
/// reads that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_and_a_refusal_of_one_device_decide_once() {
    let Some(database) = TestDatabase::create("concurrency_device_decisions").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let approver = register(&harness.router, "device-decider@example.com").await;
    let refuser = sign_in(&harness.router, "device-decider@example.com").await;
    let program = MetadataDocument::serve_device("Server agent");
    let codes = device_codes(&harness.router, &program.client_id, "").await;
    let request_id = request_for_code(&harness.router, &approver, &codes.user_code).await;
    let seen_by_refuser = request_for_code(&harness.router, &refuser, &codes.user_code).await;
    assert_eq!(request_id, seen_by_refuser, "one code names one request");
    let request_uuid: Uuid = request_id.parse().expect("a request id is a UUID");

    let decide = |cookie: &str, approve: bool| {
        let router = harness.router.clone();
        let cookie = cookie.to_owned();
        let path = format!("/oauth/requests/{request_id}");
        tokio::spawn(async move {
            let (status, _headers, _body) = send(
                &router,
                "POST",
                &path,
                Some(&json!({ "approve": approve })),
                Some(&cookie),
            )
            .await;
            status
        })
    };
    let mut blocker = harness.pool.get().await.expect("connection");
    let racing = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            oauth_authorization_requests::table
                .find(request_uuid)
                .select(oauth_authorization_requests::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;
            let racing = (decide(&approver, true), decide(&refuser, false));
            tokio::time::sleep(QUEUING_WINDOW).await;
            Ok(racing)
        })
        .await
        .expect("holding the request lock must succeed");
    drop(blocker);

    let approval = racing.0.await.expect("the approval task must not panic");
    let refusal = racing.1.await.expect("the refusal task must not panic");
    let outcomes = [approval, refusal];
    assert_eq!(
        outcomes.iter().filter(|status| status.is_success()).count(),
        1,
        "exactly one decision lands: {outcomes:?}",
    );
    assert!(
        outcomes.contains(&StatusCode::NOT_FOUND),
        "the other finds the request gone: {outcomes:?}",
    );

    let mut connection = harness.pool.get().await.expect("connection");
    let grants: i64 = oauth_grants::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("count must run");
    let (status, body) = poll(&harness.router, &program.client_id, &codes.device_code).await;
    if approval.is_success() {
        assert_eq!(grants, 1);
        assert_eq!(
            status,
            StatusCode::OK,
            "the approval is what the program reads: {body}"
        );
    } else {
        assert_eq!(grants, 0, "a refusal grants nothing");
        assert_eq!(
            body["error"], "access_denied",
            "the refusal is what it reads: {body}"
        );
    }
}

// ---------------------------------------------------------------------------
// Resource grants
// ---------------------------------------------------------------------------

/// Replaces what `team` reaches of the machines, on its own task.
fn share_machines(fleet: &Fleet, team: Uuid, every: bool, ids: &[Uuid]) -> JoinHandle<StatusCode> {
    let router = fleet.harness.router.clone();
    let cookie = fleet.owner.clone();
    let path = format!(
        "/tenancy/organizations/{}/teams/{team}/resource-grants/{}",
        fleet.organization,
        machines::KIND
    );
    let body = json!({ "every": every, "resource_ids": ids });
    tokio::spawn(async move {
        let (status, _headers, _body) =
            send(&router, "PUT", &path, Some(&body), Some(&cookie)).await;
        status
    })
}

/// What `team` reaches of the machines, as rows: `None` for every machine.
async fn team_grants(fleet: &Fleet, team: Uuid) -> Vec<Option<Uuid>> {
    let mut connection = fleet.harness.pool.get().await.expect("connection");
    resource_grants::table
        .filter(resource_grants::team_id.eq(team))
        .select(resource_grants::resource_id)
        .load(&mut connection)
        .await
        .expect("the grants must read")
}

#[tokio::test(flavor = "multi_thread")]
async fn racing_grant_changes_land_whole_and_record_each_change_once() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let fleet = Fleet::open(&database).await;
    let first = fleet.machines[0];

    // Every request queues behind the organization's lock, which the handlers
    // take first, so they all arrive together and are ordered by it.
    let mut blocker = fleet.harness.pool.get().await.expect("connection");
    let racers = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            organizations::table
                .find(fleet.organization)
                .select(organizations::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;
            let racers: Vec<JoinHandle<StatusCode>> = (0..RACERS)
                .map(|index| {
                    if index % 2 == 0 {
                        share_machines(&fleet, fleet.team_a, true, &[])
                    } else {
                        share_machines(&fleet, fleet.team_a, false, &[first])
                    }
                })
                .collect();
            tokio::time::sleep(QUEUING_WINDOW).await;
            Ok(racers)
        })
        .await
        .expect("holding the organization lock must succeed");
    drop(blocker);

    for racer in racers {
        assert_eq!(
            racer.await.expect("the request task must not panic"),
            StatusCode::OK
        );
    }

    let rows = team_grants(&fleet, fleet.team_a).await;
    assert!(
        rows == [None] || rows == [Some(first)],
        "the team ends holding exactly one of the two end states, never both: {rows:?}",
    );

    let mut connection = fleet.harness.pool.get().await.expect("connection");
    let recorded: Vec<Value> = audit_events::table
        .filter(audit_events::subject_id.eq(fleet.team_a))
        .filter(audit_events::action.eq(anubis::audit::TEAM_ACCESS_CHANGED))
        .order(audit_events::created_at.asc())
        .select(audit_events::changes)
        .load(&mut connection)
        .await
        .expect("the audit log must read");
    assert!(!recorded.is_empty(), "the first change is recorded");
    for change in &recorded {
        assert_ne!(
            change[machines::KIND]["old"],
            change[machines::KIND]["new"],
            "a request that changed nothing records nothing: {change}",
        );
    }
    let last = &recorded[recorded.len() - 1][machines::KIND]["new"];
    assert_eq!(
        last["every"],
        rows == [None],
        "the log's last word is the state the team is left in",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_deleted_while_it_is_granted_leaves_no_grant_behind() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let fleet = Fleet::open(&database).await;
    let [first, second, _third, _fourth] = fleet.machines;

    // The delete is first: the grant queues behind the deleting transaction's
    // row lock, finds the machine gone once it commits, and is refused.
    let mut deleting = fleet.harness.pool.get().await.expect("connection");
    let granting = deleting
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            diesel::delete(machines::machines::table.find(first))
                .execute(transaction)
                .await?;
            anubis::tenancy::forget_resource(transaction, machines::KIND, first).await?;
            let granting = share_machines(&fleet, fleet.team_a, false, &[first]);
            tokio::time::sleep(QUEUING_WINDOW).await;
            Ok(granting)
        })
        .await
        .expect("the delete must commit");
    drop(deleting);
    assert_eq!(
        granting.await.expect("the request task must not panic"),
        StatusCode::NOT_FOUND,
        "a machine deleted before the grant is refused as missing",
    );
    assert!(team_grants(&fleet, fleet.team_a).await.is_empty());

    // The grant is first: it holds the machine `FOR KEY SHARE` as the kind's
    // lookup does, so the delete waits until it commits and its forget then
    // sees the grant and takes it.
    let mut granting = fleet.harness.pool.get().await.expect("connection");
    let deleting = granting
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            machines::machines::table
                .find(second)
                .select(machines::machines::id)
                .for_key_share()
                .first::<Uuid>(transaction)
                .await?;
            diesel::insert_into(resource_grants::table)
                .values((
                    resource_grants::organization_id.eq(fleet.organization),
                    resource_grants::team_id.eq(fleet.team_a),
                    resource_grants::kind.eq(machines::KIND),
                    resource_grants::resource_id.eq(Some(second)),
                ))
                .execute(transaction)
                .await?;
            let pool = fleet.harness.pool.clone();
            let deleting = tokio::spawn(async move {
                let mut connection = pool.get().await.expect("connection");
                machines::delete(&mut connection, second).await
            });
            tokio::time::sleep(QUEUING_WINDOW).await;
            assert!(!deleting.is_finished(), "the delete waits for the grant");
            Ok(deleting)
        })
        .await
        .expect("the grant must commit");
    drop(granting);
    assert_eq!(
        deleting
            .await
            .expect("the delete task must not panic")
            .expect("the delete must succeed"),
        1,
    );
    assert!(
        team_grants(&fleet, fleet.team_a).await.is_empty(),
        "the delete's forget takes the grant that committed ahead of it",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_team_deleted_with_grants_takes_them_and_a_racing_grant_is_refused() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let fleet = Fleet::open(&database).await;
    assert_eq!(
        share_machines(&fleet, fleet.team_c, true, &[])
            .await
            .expect("the request task must not panic"),
        StatusCode::OK,
    );
    let (status, _headers, body) = send(
        &fleet.harness.router,
        "DELETE",
        &format!(
            "/tenancy/organizations/{}/teams/{}",
            fleet.organization, fleet.team_c
        ),
        None,
        Some(&fleet.owner),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {body}");
    assert!(
        team_grants(&fleet, fleet.team_c).await.is_empty(),
        "a deleted team's grants go with it",
    );

    // A grant queued behind the organization's lock while the team is deleted
    // finds no team once it runs, and says so rather than failing. The team
    // goes inside the transaction holding the lock, because the delete route
    // records its audit event against the organization, which waits on it.
    let mut blocker = fleet.harness.pool.get().await.expect("connection");
    let granting = blocker
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            organizations::table
                .find(fleet.organization)
                .select(organizations::id)
                .for_update()
                .first::<Uuid>(transaction)
                .await?;
            let granting = share_machines(&fleet, fleet.team_a, true, &[]);
            tokio::time::sleep(QUEUING_WINDOW).await;
            diesel::delete(teams::table.find(fleet.team_a))
                .execute(transaction)
                .await?;
            Ok(granting)
        })
        .await
        .expect("the team's delete must commit");
    drop(blocker);
    assert_eq!(
        granting.await.expect("the request task must not panic"),
        StatusCode::NOT_FOUND,
    );
    assert!(team_grants(&fleet, fleet.team_a).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_grant_while_its_record_is_deleted_never_deadlocks() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let fleet = Fleet::open(&database).await;
    let [first, second, _third, _fourth] = fleet.machines;
    assert_eq!(
        share_machines(&fleet, fleet.team_a, false, &[first, second])
            .await
            .expect("the request task must not panic"),
        StatusCode::OK,
    );

    // The application's delete takes the machine first and forgets its grants
    // second, as documented; the revocation runs in between. Neither side may
    // wait on a row the other holds.
    let mut deleting = fleet.harness.pool.get().await.expect("connection");
    let revoking = deleting
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            diesel::delete(machines::machines::table.find(first))
                .execute(transaction)
                .await?;
            let revoking = share_machines(&fleet, fleet.team_a, false, &[second]);
            tokio::time::sleep(QUEUING_WINDOW).await;
            anubis::tenancy::forget_resource(transaction, machines::KIND, first).await?;
            Ok(revoking)
        })
        .await
        .expect("the delete must commit rather than lose a deadlock");
    drop(deleting);
    assert_eq!(
        revoking.await.expect("the request task must not panic"),
        StatusCode::OK,
        "the revocation must commit rather than lose a deadlock",
    );
    assert_eq!(team_grants(&fleet, fleet.team_a).await, [Some(second)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_listing_never_waits_on_a_record_being_deleted() {
    let Some(database) = TestDatabase::create("concurrency_flow").await else {
        return;
    };
    let fleet = Fleet::open(&database).await;
    let first = fleet.machines[0];
    assert_eq!(
        share_machines(&fleet, fleet.team_a, false, &[first])
            .await
            .expect("the request task must not panic"),
        StatusCode::OK,
    );

    let mut deleting = fleet.harness.pool.get().await.expect("connection");
    let listed = deleting
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            diesel::delete(machines::machines::table.find(first))
                .execute(transaction)
                .await?;
            let listing = tokio::time::timeout(Duration::from_secs(5), fleet.grants(&fleet.owner));
            Ok(listing.await.map(|(status, _body)| status))
        })
        .await
        .expect("the delete must commit");
    assert_eq!(
        listed.ok(),
        Some(StatusCode::OK),
        "a read is answered while a record it names is being deleted",
    );
}
