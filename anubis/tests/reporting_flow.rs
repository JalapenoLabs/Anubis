//! Error reporting end to end: counting, filing, rechecking, and the ceiling;
//! a browser's faults through `POST /reporting/errors`; and the feedback and
//! bug reports people send through `POST /reporting/user-reports`.
//!
//! Each narrative takes a database of its own, because they count rows and
//! the hourly ceiling is a count across the whole table. The tracker is a fake
//! that records what it was asked, except in the narratives about GitHub
//! itself, which run the real client against a fake GitHub on loopback.
//! Cloudflare Turnstile is a fake on loopback too: nothing here calls GitHub or
//! Cloudflare.
//!
//! The browser's report is a recording (`fixtures/reporting/`): what the
//! package's error reporter posted from headless Chromium when a minimal Vite
//! build of it threw, beside the source map that build wrote. The frontend's
//! own test holds the reporter to the same payload, so the two halves cannot
//! drift apart without one of them failing.
//!
//! Requires `DATABASE_URL`; without it every narrative logs a skip and passes.

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anubis::auth::CurrentUser;
use anubis::auth::secret_box::SecretKey;
use anubis::config::AppConfig;
use anubis::credentials::{Catalog, TurnstileSecret, Verdict};
use anubis::db::DbPool;
use anubis::http::ApiError;
use anubis::jobs::Job;
use anubis::rate_limit::{RateLimitConfig, RateLimiter};
use anubis::reporting::github::{Credentials, CredentialsFuture, GitHub, Target, Usage};
use anubis::reporting::turnstile::Turnstile;
use anubis::reporting::{
    DEFAULT_NEW_BROWSER_FAULTS, ErrorLayer, FileErrorReport, FileUserReport, FiledIssue, Filer,
    Intake, MAX_ISSUES_PER_WINDOW, NewIssue, Outcome, Report, Reporter, SecretPattern, Source,
    SourceMaps, Tracker, TrackerError, TrackerFuture, record, register_secret_patterns,
};
use anubis::roles::RoleSet;
use anubis::schema::{error_reports, jobs, staff_channel_deliveries, user_reports, users};
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CONTENT_TYPE, COOKIE, USER_AGENT};
use axum::http::{HeaderMap, HeaderName, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Extension, Router};
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use http_body_util::BodyExt;
use serde_json::{Value as JsonValue, json};
use support::oauth::{MetadataDocument, OPERATOR_RESOURCE, connect, connect_to, mcp, mcp_at};
use support::{Harness, TestDatabase, console, register, send};
use tower::ServiceExt;
use tracing_subscriber::layer::SubscriberExt as _;
use uuid::Uuid;

/// What the fake tracker answers `create` with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Accept,
    NotConfigured,
    Refuse,
    Unavailable,
}

/// A tracker that remembers what it was asked and answers as told.
#[derive(Debug)]
struct FakeTracker {
    state: Mutex<FakeState>,
}

#[derive(Debug)]
struct FakeState {
    answer: Answer,
    created: Vec<NewIssue>,
    comments: Vec<(i64, String)>,
    /// What `find_open` reports, as an issue a dead attempt filed.
    orphan: Option<FiledIssue>,
    /// Whether `is_open` says the issue is still open.
    open: bool,
}

impl FakeTracker {
    fn new(answer: Answer) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                answer,
                created: Vec::new(),
                comments: Vec::new(),
                orphan: None,
                open: true,
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state
            .lock()
            .expect("the fake's lock must not be poisoned")
    }

    fn failure(answer: Answer) -> Option<TrackerError> {
        match answer {
            Answer::Accept => None,
            Answer::NotConfigured => Some(TrackerError::not_configured()),
            Answer::Refuse => Some(TrackerError::refused("GitHub refused the token (401).")),
            Answer::Unavailable => {
                Some(TrackerError::unavailable("GitHub is having trouble (502)."))
            }
        }
    }
}

impl Tracker for FakeTracker {
    fn create<'a>(&'a self, issue: &'a NewIssue) -> TrackerFuture<'a, FiledIssue> {
        Box::pin(async move {
            let mut state = self.state();
            if let Some(error) = Self::failure(state.answer) {
                return Err(error);
            }
            state.created.push(issue.clone());
            let number = i64::try_from(state.created.len()).expect("a small count") + 100;
            Ok(FiledIssue {
                number,
                url: format!("https://github.com/o/r/issues/{number}"),
            })
        })
    }

    fn find_open<'a>(&'a self, _fingerprint: &'a str) -> TrackerFuture<'a, Option<FiledIssue>> {
        Box::pin(async move { Ok(self.state().orphan.clone()) })
    }

    fn is_open(&self, _number: i64) -> TrackerFuture<'_, bool> {
        Box::pin(async move { Ok(self.state().open) })
    }

    fn comment<'a>(&'a self, number: i64, body: &'a str) -> TrackerFuture<'a, ()> {
        Box::pin(async move {
            self.state().comments.push((number, body.to_owned()));
            Ok(())
        })
    }
}

/// One fault, as the same broken query reports it against a different row.
fn fault(row: usize) -> Report {
    Report::new(
        Source::Server,
        "http.request.failed",
        format!("GET /operator/entries/{row} failed: no column `titel`"),
    )
    .signature(format!("GET /operator/entries/{row}\nno column `titel`"))
    .fact("Request id", format!("request-{row}"))
}

/// Every filing job waiting in the queue, decoded, oldest first.
async fn queued_jobs(connection: &mut AsyncPgConnection) -> Vec<FileErrorReport> {
    let payloads: Vec<JsonValue> = jobs::table
        .filter(jobs::kind.eq(FileErrorReport::KIND))
        .order(jobs::created_at.asc())
        .select(jobs::payload)
        .load(connection)
        .await
        .expect("the queue must be readable");
    diesel::delete(jobs::table.filter(jobs::kind.eq(FileErrorReport::KIND)))
        .execute(connection)
        .await
        .expect("the queue must be clearable");

    payloads
        .into_iter()
        .map(|payload| serde_json::from_value(payload).expect("a filing job decodes"))
        .collect()
}

/// The row's state, issue number, and occurrence count.
async fn row(
    connection: &mut AsyncPgConnection,
    fingerprint: &str,
) -> (String, Option<i64>, i64, Option<String>) {
    error_reports::table
        .find(fingerprint)
        .select((
            error_reports::state,
            error_reports::issue_number,
            error_reports::occurrences,
            error_reports::failure,
        ))
        .first(connection)
        .await
        .expect("the row must exist")
}

/// Moves the row's last call to the tracker `minutes` into the past.
async fn age(connection: &mut AsyncPgConnection, fingerprint: &str, minutes: i64) {
    diesel::sql_query(format!(
        "UPDATE error_reports SET checked_at = now() - interval '{minutes} minutes' \
         WHERE fingerprint = '{fingerprint}'"
    ))
    .execute(connection)
    .await
    .expect("the row must be ageable");
}

async fn database(narrative: &str) -> Option<(TestDatabase, DbPool)> {
    let database = TestDatabase::create(narrative).await?;
    let pool = database.pool().await;
    Some((database, pool))
}

#[tokio::test]
async fn a_fault_in_a_loop_files_one_issue_and_counts_the_rest() {
    let Some((_database, pool)) = database("reporting_flow loop").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    let mut outcomes = Vec::new();
    for occurrence in 0..50 {
        outcomes.push(
            record(&mut connection, &fault(occurrence))
                .await
                .expect("an occurrence must record"),
        );
    }

    assert_eq!(outcomes[0], Outcome::Queued, "the first occurrence files");
    assert!(
        outcomes[1..]
            .iter()
            .all(|outcome| *outcome == Outcome::Counted),
        "every recurrence is counted, not filed: {outcomes:?}",
    );

    let filings = queued_jobs(&mut connection).await;
    assert_eq!(filings.len(), 1, "one fault is one filing job");

    let tracker = FakeTracker::new(Answer::Accept);
    let filer = Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    );
    filer
        .file(filings[0].clone())
        .await
        .expect("filing must succeed");
    // At least once: a second delivery of the same job files nothing more.
    filer
        .file(filings[0].clone())
        .await
        .expect("a repeated delivery must succeed");

    let created = tracker.state().created.clone();
    assert_eq!(created.len(), 1, "one issue, however often it ran");
    assert!(
        created[0]
            .title
            .starts_with("[server] GET /operator/entries/")
    );
    assert!(created[0].body.contains(&filings[0].fingerprint));
    assert_eq!(created[0].labels, vec!["bug".to_owned()]);

    let (state, issue, occurrences, _failure) = row(&mut connection, &filings[0].fingerprint).await;
    assert_eq!(state, "open");
    assert_eq!(issue, Some(101));
    assert_eq!(occurrences, 50);
}

#[tokio::test]
async fn nothing_is_filed_while_nothing_is_configured_and_the_count_survives() {
    let Some((_database, pool)) = database("reporting_flow unconfigured").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    record(&mut connection, &fault(1))
        .await
        .expect("an occurrence must record");
    let filings = queued_jobs(&mut connection).await;

    let tracker = FakeTracker::new(Answer::NotConfigured);
    Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    )
    .file(filings[0].clone())
    .await
    .expect("an unconfigured tracker is not a job failure");

    record(&mut connection, &fault(2))
        .await
        .expect("a recurrence must record");

    let (state, issue, occurrences, failure) = row(&mut connection, &filings[0].fingerprint).await;
    assert_eq!(state, "unconfigured");
    assert_eq!(issue, None);
    assert_eq!(occurrences, 2, "the fault is still counted");
    assert!(failure.is_some_and(|text| text.contains("No issue tracker")));
    assert!(tracker.state().created.is_empty());
}

#[tokio::test]
async fn an_outage_fails_the_job_so_the_queue_retries_it_and_a_refusal_does_not() {
    let Some((_database, pool)) = database("reporting_flow retry").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    record(&mut connection, &fault(1))
        .await
        .expect("an occurrence must record");
    let filing = queued_jobs(&mut connection).await.remove(0);

    let tracker = FakeTracker::new(Answer::Unavailable);
    let filer = Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    );
    filer
        .file(filing.clone())
        .await
        .expect_err("an outage fails the job, which is what retries it");
    assert_eq!(
        row(&mut connection, &filing.fingerprint).await.0,
        "queued",
        "a filing the queue will retry stays queued",
    );

    tracker.state().answer = Answer::Accept;
    filer
        .file(filing.clone())
        .await
        .expect("the retry must succeed once the outage passes");
    assert_eq!(row(&mut connection, &filing.fingerprint).await.0, "open");

    // A refusal on a different fault is recorded and the job succeeds, because
    // a revoked token would refuse every retry too.
    record(
        &mut connection,
        &Report::new(Source::Worker, "panic", "boom"),
    )
    .await
    .expect("an occurrence must record");
    let refused = queued_jobs(&mut connection).await.remove(0);
    tracker.state().answer = Answer::Refuse;
    filer
        .file(refused.clone())
        .await
        .expect("a refusal is not a job failure");

    let (state, issue, _occurrences, failure) = row(&mut connection, &refused.fingerprint).await;
    assert_eq!(state, "failed");
    assert_eq!(issue, None);
    assert_eq!(failure.as_deref(), Some("GitHub refused the token (401)."));
}

#[tokio::test]
async fn a_burst_of_new_faults_files_exactly_the_ceiling() {
    let Some((_database, pool)) = database("reporting_flow ceiling").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    let mut queued = 0;
    let mut withheld = 0;
    for distinct in 0..15 {
        let report = Report::new(
            Source::Browser,
            "browser.uncaught",
            format!("fault {distinct}"),
        )
        // Words rather than digits, which normalization would merge.
        .signature(format!("fault {}", "x".repeat(distinct + 1)));
        match record(&mut connection, &report)
            .await
            .expect("an occurrence must record")
        {
            Outcome::Queued => queued += 1,
            Outcome::Withheld => withheld += 1,
            other => panic!("a new fault is filed or withheld, not {other:?}"),
        }
    }

    assert_eq!(queued, MAX_ISSUES_PER_WINDOW);
    assert_eq!(withheld, 15 - MAX_ISSUES_PER_WINDOW);
}

#[tokio::test]
async fn a_retry_adopts_the_issue_an_earlier_attempt_filed() {
    let Some((_database, pool)) = database("reporting_flow adopt").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    // The first filing is granted and its process dies before it records
    // anything: the job is gone and the row still says it may have created.
    record(&mut connection, &fault(1))
        .await
        .expect("an occurrence must record");
    let abandoned = queued_jobs(&mut connection).await.remove(0);
    age(&mut connection, &abandoned.fingerprint, 20).await;

    assert_eq!(
        record(&mut connection, &fault(2))
            .await
            .expect("a recurrence must record"),
        Outcome::Queued,
        "a filing abandoned past the backoff is filed again",
    );
    let retry = queued_jobs(&mut connection).await.remove(0);
    assert_eq!(
        serde_json::to_value(retry.action).expect("an action serializes")["retrying"],
        true,
    );

    let tracker = FakeTracker::new(Answer::Accept);
    tracker.state().orphan = Some(FiledIssue {
        number: 77,
        url: "https://github.com/o/r/issues/77".to_owned(),
    });
    Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    )
    .file(retry)
    .await
    .expect("the retry must succeed");

    assert!(tracker.state().created.is_empty(), "nothing filed twice");
    assert_eq!(
        row(&mut connection, &abandoned.fingerprint).await.1,
        Some(77)
    );
}

#[tokio::test]
async fn an_open_issue_is_told_the_count_and_a_closed_one_is_filed_again() {
    let Some((_database, pool)) = database("reporting_flow recheck").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    let tracker = FakeTracker::new(Answer::Accept);
    let filer = Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    );

    record(&mut connection, &fault(1))
        .await
        .expect("an occurrence must record");
    let first = queued_jobs(&mut connection).await.remove(0);
    filer
        .file(first.clone())
        .await
        .expect("filing must succeed");

    // Four more inside the hour are counted and nothing is asked.
    for occurrence in 2..=5 {
        assert_eq!(
            record(&mut connection, &fault(occurrence))
                .await
                .expect("a recurrence must record"),
            Outcome::Counted
        );
    }

    // An hour on, the next occurrence rechecks, and the open issue hears how
    // many times it happened since it was filed.
    age(&mut connection, &first.fingerprint, 61).await;
    assert_eq!(
        record(&mut connection, &fault(6))
            .await
            .expect("a recurrence must record"),
        Outcome::Rechecking
    );
    filer
        .file(queued_jobs(&mut connection).await.remove(0))
        .await
        .expect("the recheck must succeed");

    let comments = tracker.state().comments.clone();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].0, 101);
    assert!(
        comments[0]
            .1
            .starts_with("Seen 5 more times since this issue was last updated, 6 in all"),
        "{}",
        comments[0].1
    );

    // Somebody closes it, and the fault comes back.
    tracker.state().open = false;
    age(&mut connection, &first.fingerprint, 61).await;
    record(&mut connection, &fault(7))
        .await
        .expect("a recurrence must record");
    filer
        .file(queued_jobs(&mut connection).await.remove(0))
        .await
        .expect("the recheck must succeed");

    let created = tracker.state().created.clone();
    assert_eq!(
        created.len(),
        2,
        "a recurrence after a close is a fresh issue"
    );
    assert!(created[1].body.contains("came back after #101 was closed"));
    assert_eq!(row(&mut connection, &first.fingerprint).await.1, Some(102));
}

/// What the fake GitHub saw, and the credentials' record of how they fared.
#[derive(Debug, Default)]
struct GitHubLog {
    requests: Vec<(String, Option<String>, JsonValue)>,
    usage: Vec<String>,
}

/// Credentials that hand out one token, or none, and remember their usage.
#[derive(Debug)]
struct Recorded {
    token: Option<&'static str>,
    log: Arc<Mutex<GitHubLog>>,
}

impl Credentials for Recorded {
    fn target(&self) -> CredentialsFuture<'_, Result<Option<Target>, TrackerError>> {
        Box::pin(async move {
            Ok(self.token.map(|token| {
                Target::new("mooreslabaiv1/benchmark", token).expect("a valid repository")
            }))
        })
    }

    fn record<'a>(&'a self, _target: &'a Target, usage: Usage<'a>) -> CredentialsFuture<'a, ()> {
        Box::pin(async move {
            let entry = match usage {
                Usage::Accepted => "accepted".to_owned(),
                Usage::Refused(reason) => format!("refused: {reason}"),
            };
            self.log.lock().expect("unpoisoned").usage.push(entry);
        })
    }
}

/// A GitHub on loopback that accepts one token and refuses every other.
async fn fake_github(log: Arc<Mutex<GitHubLog>>) -> String {
    async fn issues(
        State(log): State<Arc<Mutex<GitHubLog>>>,
        headers: HeaderMap,
        body: String,
    ) -> (StatusCode, String) {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let version = headers
            .get("x-github-api-version")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let parsed: JsonValue = serde_json::from_str(&body).unwrap_or_default();
        log.lock()
            .expect("unpoisoned")
            .requests
            .push((version, authorization.clone(), parsed));

        if authorization.as_deref() != Some("Bearer github_pat_good") {
            return (
                StatusCode::UNAUTHORIZED,
                r#"{"message":"Bad credentials"}"#.to_owned(),
            );
        }
        (
            StatusCode::CREATED,
            r#"{"number":5,"html_url":"https://github.com/mooreslabaiv1/benchmark/issues/5","state":"open"}"#
                .to_owned(),
        )
    }

    let app = Router::new()
        .route("/repos/mooreslabaiv1/benchmark/issues", post(issues))
        .with_state(log);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback must bind");
    let address = listener.local_addr().expect("a bound address");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("the fake GitHub serves");
    });
    format!("http://{address}")
}

fn new_issue() -> NewIssue {
    NewIssue {
        title: "[server] boom".to_owned(),
        body: "body".to_owned(),
        labels: vec!["bug".to_owned()],
    }
}

#[tokio::test]
async fn github_files_with_the_token_and_records_how_it_fared() {
    let log = Arc::new(Mutex::new(GitHubLog::default()));
    let api_root = fake_github(Arc::clone(&log)).await;

    let good = GitHub::with_api_root(
        Arc::new(Recorded {
            token: Some("github_pat_good"),
            log: Arc::clone(&log),
        }),
        &api_root,
    );
    let filed = good.create(&new_issue()).await.expect("a good token files");
    assert_eq!(filed.number, 5);
    assert_eq!(
        filed.url,
        "https://github.com/mooreslabaiv1/benchmark/issues/5"
    );

    let revoked = GitHub::with_api_root(
        Arc::new(Recorded {
            token: Some("github_pat_revoked"),
            log: Arc::clone(&log),
        }),
        &api_root,
    );
    let refusal = revoked
        .create(&new_issue())
        .await
        .expect_err("a revoked token is refused");
    assert!(refusal.is_refused());

    let log = log.lock().expect("unpoisoned");
    let (version, authorization, body) = &log.requests[0];
    assert_eq!(version, "2022-11-28", "every request pins the API version");
    assert_eq!(authorization.as_deref(), Some("Bearer github_pat_good"));
    assert_eq!(body["title"], "[server] boom");
    assert_eq!(body["labels"][0], "bug");

    assert_eq!(log.usage[0], "accepted");
    assert!(log.usage[1].starts_with("refused: GitHub refused the token (401)"));
    assert!(
        log.usage.iter().all(|entry| !entry.contains("github_pat")),
        "no record of a refusal may quote the token: {:?}",
        log.usage
    );
}

#[tokio::test]
async fn github_with_no_token_calls_nobody() {
    let log = Arc::new(Mutex::new(GitHubLog::default()));
    let api_root = fake_github(Arc::clone(&log)).await;

    let unconfigured = GitHub::with_api_root(
        Arc::new(Recorded {
            token: None,
            log: Arc::clone(&log),
        }),
        &api_root,
    );
    let error = unconfigured
        .create(&new_issue())
        .await
        .expect_err("nothing configured files nothing");

    assert!(error.is_not_configured());
    let log = log.lock().expect("unpoisoned");
    assert!(log.requests.is_empty(), "GitHub must not be called");
    assert!(log.usage.is_empty());
}

/// A handler that answers 500 from an unexpected state without logging why.
async fn unexplained() -> Result<&'static str, anubis::http::ApiError> {
    Err(anubis::http::ApiError::internal())
}

/// A handler that panics, which the framework must answer rather than drop.
async fn panicking() -> &'static str {
    panic!("the handler fell over");
}

#[tokio::test]
async fn a_500_nobody_logged_is_reported_and_a_panic_answers_500() {
    let Some((_database, pool)) = database("reporting_flow instrument").await else {
        return;
    };

    let (reporter, inbox) = Reporter::new(Source::Server);
    let app = anubis::reporting::instrument(
        Router::new()
            .route("/entries/{id}", get(unexplained))
            .route("/explode", get(panicking)),
        reporter.clone(),
    );

    for path in ["/entries/1", "/entries/2", "/explode"] {
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).expect("a request"))
            .await
            .expect("the router answers");
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{path}"
        );
    }

    // Drain what was reported, then stop.
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let draining = tokio::spawn(inbox.run(pool.clone(), async move {
        let _stopped = stopped.await;
    }));
    let _sent = stop.send(());
    draining.await.expect("the inbox drains");

    let mut connection = pool.get().await.expect("a connection");
    let faults: Vec<(String, String, i64)> = error_reports::table
        .select((
            error_reports::kind,
            error_reports::title,
            error_reports::occurrences,
        ))
        .load(&mut connection)
        .await
        .expect("the reports are readable");

    assert_eq!(
        faults,
        vec![(
            "http.request.failed".to_owned(),
            "[server] GET /entries/{id} answered 500 without logging why".to_owned(),
            2,
        )],
        "two requests to one route are one fault, and the panic is the panic hook's to report",
    );
}

/// Fails quoting a secret of the application's own, the way a vendor's refusal
/// quotes the key it refused.
async fn leaking_ledger() -> Result<&'static str, ApiError> {
    tracing::error!(
        error.message = "the ledger refused lgr_live_Zk3Q9xW2pL8mN4vB7cR1 for ada%40example.com",
        "the ledger could not be read: {{error.message}}",
    );
    Err(ApiError::internal())
}

#[tokio::test]
async fn an_applications_own_secret_is_masked_wherever_a_report_quotes_it() {
    let Some((_database, pool)) = database("reporting_flow application secrets").await else {
        return;
    };

    // What an application does at boot, beside creating its reporter. The
    // patterns are the process's, so they reach the request span and the
    // capture layer without being handed to either. Nothing else in this
    // binary quotes these shapes, so registering them here changes no other
    // narrative.
    register_secret_patterns([
        SecretPattern::prefixed("lgr_live_").expect("a valid prefix"),
        SecretPattern::field("x-ledger-key").expect("a valid name"),
    ])
    .expect("the patterns compile together");
    let (reporter, inbox) = Reporter::new(Source::Server);
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(ErrorLayer::new(reporter.clone())),
    );
    let reporter = reporter.with_fact("Ledger", "lgr_live_Zk3Q9xW2pL8mN4vB7cR1");
    let app = anubis::server::harden(
        anubis::reporting::instrument(
            Router::new().route("/ledger", get(leaking_ledger)),
            reporter.clone(),
        ),
        pool.clone(),
        &support::Harness::config(),
    );

    let response = app
        .oneshot(
            Request::get("/ledger?x-ledger-key=Zk3Q9xW2&page=2")
                .body(Body::empty())
                .expect("a request"),
        )
        .await
        .expect("the router answers");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let draining = tokio::spawn(inbox.run(pool.clone(), async move {
        let _stopped = stopped.await;
    }));
    let _sent = stop.send(());
    draining.await.expect("the inbox drains");

    let mut connection = pool.get().await.expect("a connection");
    let faults = recorded_faults(&mut connection).await;
    assert_eq!(faults.len(), 1, "{faults:#?}");
    let fault = &faults[0];
    assert_eq!(
        fault.fact("Query"),
        Some("x-ledger-key=[redacted]&page=2"),
        "the request span's query masks the application's field: {fault:#?}",
    );
    assert_eq!(
        fault.fact("Ledger"),
        Some("[redacted secret]"),
        "a reporter's fact masks the application's shape: {fault:#?}",
    );

    let (title, sample): (String, JsonValue) = error_reports::table
        .select((error_reports::title, error_reports::sample))
        .first(&mut connection)
        .await
        .expect("the fault is stored");
    let stored = format!("{title}\n{sample}");
    assert!(
        title.contains("refused [redacted secret] for [redacted email]"),
        "the captured log line masks the application's shape, and the escaped address \
         after decoding: {title}",
    );
    for secret in ["lgr_live_", "Zk3Q9xW2", "ada%40example.com"] {
        assert!(
            !stored.contains(secret),
            "{secret} reached the row: {stored}"
        );
    }
}

/// Fails the way an application's handler does, for whoever is signed in: it
/// logs why at `ERROR` and answers the generic `500`.
async fn failing_thing(CurrentUser(_user): CurrentUser) -> Result<&'static str, ApiError> {
    tracing::error!(
        error.message = "connection refused",
        "the thing could not be read: {{error.message}}",
    );
    Err(ApiError::internal())
}

/// A JSON-RPC call of the tool `name`, with no arguments.
fn tool_call(name: &str) -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": name, "arguments": {} },
    })
}

/// One recorded fault as the narrative reads it.
#[derive(Debug)]
struct RecordedFault {
    fingerprint: String,
    source: String,
    kind: String,
    /// The latest occurrence's facts, by label.
    facts: Vec<(String, String)>,
}

impl RecordedFault {
    fn fact(&self, label: &str) -> Option<&str> {
        self.facts
            .iter()
            .find(|(held, _value)| held == label)
            .map(|(_label, value)| value.as_str())
    }
}

/// Every fault recorded, with what its latest occurrence said.
async fn recorded_faults(connection: &mut AsyncPgConnection) -> Vec<RecordedFault> {
    let rows: Vec<(String, String, String, JsonValue)> = error_reports::table
        .select((
            error_reports::fingerprint,
            error_reports::source,
            error_reports::kind,
            error_reports::sample,
        ))
        .load(connection)
        .await
        .expect("the reports are readable");

    rows.into_iter()
        .map(|(fingerprint, source, kind, sample)| RecordedFault {
            fingerprint,
            source,
            kind,
            facts: sample["facts"]
                .as_array()
                .expect("a sample carries its facts")
                .iter()
                .map(|fact| {
                    (
                        fact["label"].as_str().unwrap_or_default().to_owned(),
                        fact["value"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect(),
        })
        .collect()
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one linear narrative: one account fails in three places, and the faults are read back and filed"
)]
async fn a_fault_names_who_it_happened_to_and_a_connected_clients_is_filed_apart() {
    let Some(database) = TestDatabase::create("reporting_flow request").await else {
        return;
    };
    let harness = Harness::boot(&database).await;
    let pool = harness.pool.clone();

    // Captured first and stamped once the process knows its build, in the
    // order an application boots: the layer's clone must carry the fact.
    let (reporter, inbox) = Reporter::new(Source::Server);
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(ErrorLayer::new(reporter.clone())),
    );
    let reporter = reporter.with_fact("Build", "8fefac2");

    let things = Router::new()
        .route("/things/{thing_id}", get(failing_thing))
        .layer(Extension(pool.clone()));
    let app = anubis::server::harden(
        anubis::reporting::instrument(harness.router.clone().merge(things), reporter.clone()),
        pool.clone(),
        &Harness::config(),
    );

    // One person, in a browser, with a client connected to each endpoint.
    let email = format!("reporting-{}@example.com", Uuid::new_v4());
    let cookie = register(&harness.router, &email).await;
    let mut connection = pool.get().await.expect("a connection");
    diesel::update(users::table.filter(users::email.eq(&email)))
        .set(users::platform_roles.eq(vec!["operator".to_owned()]))
        .execute(&mut connection)
        .await
        .expect("the role is granted");
    let account: Uuid = users::table
        .filter(users::email.eq(&email))
        .select(users::id)
        .first(&mut connection)
        .await
        .expect("the account exists");
    let document = MetadataDocument::serve("Claude Code");
    let reader = connect(&harness.router, &cookie, &document.client_id, "notes:read").await;
    let operator = connect_to(
        &harness.router,
        &cookie,
        &document.client_id,
        console::SCOPE_READ,
        OPERATOR_RESOURCE,
    )
    .await;

    // A route that fails in the browser.
    let (status, _headers, _body) = send(
        &app,
        "GET",
        "/things/42?email=a%40b.com&token=secret&code=spent",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    // A tool that breaks its own output schema, which the framework logs from
    // the task the protocol layer runs the call on.
    let (status, _headers, answer) = mcp(
        &app,
        Some(&reader.access_token),
        &tool_call("misreport"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["isError"], true, "body: {answer}");

    // A console tool whose dispatched route fails, on the second endpoint.
    let (status, _headers, answer) = mcp_at(
        &app,
        console::PATH,
        Some(&operator.access_token),
        &tool_call("read_broken_ledger"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {answer}");
    assert_eq!(answer["result"]["isError"], true, "body: {answer}");

    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let draining = tokio::spawn(inbox.run(pool.clone(), async move {
        let _stopped = stopped.await;
    }));
    let _sent = stop.send(());
    draining.await.expect("the inbox drains");

    let faults = recorded_faults(&mut connection).await;
    let account = account.to_string();
    let find = |kind: &str| {
        faults
            .iter()
            .find(|fault| fault.kind == kind)
            .unwrap_or_else(|| panic!("a fault logged by {kind} in {faults:#?}"))
    };

    let browser = find("reporting_flow");
    assert_eq!(browser.source, "server");
    for (label, expected) in [
        ("Method", "GET"),
        ("Route", "/things/{thing_id}"),
        ("Path", "/things/42"),
        (
            "Query",
            "email=[redacted email]&token=[redacted]&code=[redacted]",
        ),
        ("Account", account.as_str()),
        ("Build", "8fefac2"),
    ] {
        assert_eq!(
            browser.fact(label),
            Some(expected),
            "{label} in {browser:#?}"
        );
    }

    let tool = find("anubis::mcp");
    assert_eq!(
        tool.source, "mcp",
        "a fault in a tool is the connected client's"
    );
    assert_eq!(tool.fact("Route"), Some("/mcp"), "{tool:#?}");
    assert_eq!(tool.fact("Account"), Some(account.as_str()), "{tool:#?}");
    assert_eq!(tool.fact("Build"), Some("8fefac2"), "{tool:#?}");

    let dispatched = find("reporting_flow::support::console");
    assert_eq!(
        dispatched.source, "mcp",
        "a route a tool dispatches runs inside the tool's call"
    );
    assert_eq!(
        dispatched.fact("Route"),
        Some("/mcp/operator"),
        "{dispatched:#?}"
    );
    assert_eq!(
        dispatched.fact("Account"),
        Some(account.as_str()),
        "{dispatched:#?}"
    );

    assert_eq!(
        faults.len(),
        3,
        "each failure is one fault, and none is reported twice: {faults:#?}",
    );

    // Filing the tool's fault opens an issue that names its source, and says
    // when the occurrence it quotes happened.
    let filing = queued_jobs(&mut connection)
        .await
        .into_iter()
        .find(|job| job.fingerprint == tool.fingerprint)
        .expect("the tool's fault is queued for filing");
    let tracker = FakeTracker::new(Answer::Accept);
    Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    )
    .file(filing)
    .await
    .expect("filing must succeed");
    let created = tracker.state().created.clone();
    assert_eq!(created.len(), 1);
    assert!(
        created[0].title.starts_with("[mcp] "),
        "{}",
        created[0].title
    );
    assert!(
        created[0].body.contains("| Source | `mcp` |"),
        "{}",
        created[0].body
    );
    assert!(
        created[0]
            .body
            .contains("The occurrence quoted here happened at "),
        "{}",
        created[0].body
    );
}

// ---- A browser's faults, and the reports people write ----

/// What the package's error reporter posted from headless Chromium, recorded.
const RECORDED_REPORT: &str = include_str!("fixtures/reporting/thrown-error.json");

/// The script the recorded stack names, whose map the build wrote.
const RECORDED_SCRIPT: &str = "index-Dosbp4Bq.js";

/// That build's source map, with its `sourcesContent` left out.
const RECORDED_MAP: &str = include_str!("fixtures/reporting/recorded.js.map");

/// The user agent every request below says it comes from.
const BROWSER: &str = "Mozilla/5.0 (X11; Linux x86_64) Chrome/141.0 Safari/537.36";

/// The Turnstile secret the fake Cloudflare accepts, and the one token it does.
const GOOD_SECRET: &str = "turnstile-secret-the-fake-accepts";
const GOOD_TOKEN: &str = "a-token-a-person-earned";

/// A directory removed when the narrative ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("anubis-reporting-flow-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("the temporary directory is writable");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

/// The recorded build's maps, where a deployment's `SOURCE_MAPS_DIR` would hold them.
fn recorded_maps() -> (Scratch, SourceMaps) {
    let scratch = Scratch::new();
    let assets = scratch.path().join("assets");
    std::fs::create_dir_all(&assets).expect("the maps directory is writable");
    std::fs::write(assets.join(format!("{RECORDED_SCRIPT}.map")), RECORDED_MAP)
        .expect("the map is written");
    let maps = SourceMaps::open(scratch.path()).expect("the maps directory is readable");
    (scratch, maps)
}

/// A configuration that seals credentials, with the limiter on and clients
/// told apart by the address a trusted proxy names.
fn deployment_config() -> AppConfig {
    let key = SecretKey::generate().to_base64();
    AppConfig::from_lookup(move |name| match name {
        "ANUBIS_ENV" => Some("test".to_owned()),
        "APP_URL" => Some("https://app.example.com".to_owned()),
        "ANUBIS_SECRET_KEY" => Some(key.clone()),
        _other => None,
    })
    .expect("the test config must parse")
}

/// A limiter that is on, keyed by `x-forwarded-for`, so each narrative can be
/// several clients from one test.
fn limiter() -> RateLimiter {
    RateLimiter::new(&RateLimitConfig {
        disabled: false,
        trusted_proxy_header: Some(HeaderName::from_static("x-forwarded-for")),
    })
}

/// The credentials store, seeded with `turnstile_secret` when one is given,
/// its Turnstile check pointed at `siteverify`.
async fn credentials_store(
    pool: &DbPool,
    config: &AppConfig,
    siteverify: &str,
    turnstile_secret: Option<&'static str>,
) -> anubis::credentials::Credentials {
    let roles =
        RoleSet::from_yaml("roles:\n  default:\n    models: {}\n").expect("roles must parse");
    anubis::credentials::Credentials::builder(pool.clone(), config, &roles)
        .catalog(Catalog::framework().with_check(
            anubis::credentials::TURNSTILE_SECRET_KEY,
            TurnstileSecret::with_url(siteverify),
        ))
        .seed_from(move |name| {
            (name == anubis::credentials::TURNSTILE_SECRET_KEY)
                .then(|| turnstile_secret.map(str::to_owned))
                .flatten()
        })
        .start()
        .await
        .expect("the store must open")
}

/// The reporting routes as an application mounts them.
fn reporting_routes(
    pool: &DbPool,
    credentials: &anubis::credentials::Credentials,
    limiter: &RateLimiter,
    maps: SourceMaps,
    siteverify: &str,
) -> Router {
    let intake = Intake::builder(pool.clone(), credentials, limiter)
        .source_maps(maps)
        .turnstile(Turnstile::with_url(siteverify))
        .build();
    Router::new().nest(
        "/reporting",
        anubis::reporting::errors_router(intake.clone())
            .merge(anubis::reporting::user_reports_router(intake)),
    )
}

/// Posts `body` to `path` from the client at `address`, signed in as `session` or not.
async fn post_from(
    router: &Router,
    path: &str,
    body: &JsonValue,
    address: &str,
    session: Option<&str>,
) -> (StatusCode, JsonValue) {
    let mut request = Request::post(path)
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, BROWSER)
        .header("x-forwarded-for", address);
    if let Some(session) = session {
        request = request.header(COOKIE, format!("anubis_session={session}"));
    }
    let response = router
        .clone()
        .oneshot(
            request
                .body(Body::from(body.to_string()))
                .expect("a request"),
        )
        .await
        .expect("the router answers");

    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("the body collects")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(JsonValue::Null),
    )
}

/// Every filing job of kind `Kind` waiting in the queue, decoded, then cleared.
async fn queued<Kind: Job + serde::de::DeserializeOwned>(
    connection: &mut AsyncPgConnection,
) -> Vec<Kind> {
    let payloads: Vec<JsonValue> = jobs::table
        .filter(jobs::kind.eq(Kind::KIND))
        .order(jobs::created_at.asc())
        .select(jobs::payload)
        .load(connection)
        .await
        .expect("the queue must be readable");
    diesel::delete(jobs::table.filter(jobs::kind.eq(Kind::KIND)))
        .execute(connection)
        .await
        .expect("the queue must be clearable");

    payloads
        .into_iter()
        .map(|payload| serde_json::from_value(payload).expect("a filing job decodes"))
        .collect()
}

/// A browser fault distinct from every other one this narrative sends.
fn invented_fault(index: usize) -> JsonValue {
    json!({
        "kind": "error",
        // Words rather than digits, which normalization would merge.
        "message": format!("Error: invented {}", "x".repeat(index + 1)),
        "page": "/dashboard",
        "build": "1.4.0",
    })
}

#[tokio::test]
async fn a_thrown_error_in_the_browser_becomes_one_issue_with_its_repeats_counted() {
    let Some((_database, pool)) = database("reporting_flow browser").await else {
        return;
    };
    let (_scratch, maps) = recorded_maps();
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());
    let router = reporting_routes(&pool, &credentials, &limiter(), maps, "http://127.0.0.1:9/");

    // The same fault, thrown in three browsers on three different pages.
    let recorded: JsonValue = serde_json::from_str(RECORDED_REPORT).expect("the recording parses");
    for (visitor, team) in [
        ("198.51.100.1", "7f0c2b9e-1d3a-4c5e-8f60-1a2b3c4d5e6f"),
        ("198.51.100.2", "00000000-0000-4000-8000-000000000002"),
        ("198.51.100.3", "00000000-0000-4000-8000-000000000003"),
    ] {
        let mut report = recorded.clone();
        report["page"] = json!(format!("/teams/{team}/dashboard"));
        let (status, _body) = post_from(&router, "/reporting/errors", &report, visitor, None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{visitor}");
    }

    let mut connection = pool.get().await.expect("a connection");
    let faults: Vec<(String, String, String, i64)> = error_reports::table
        .select((
            error_reports::source,
            error_reports::kind,
            error_reports::title,
            error_reports::occurrences,
        ))
        .load(&mut connection)
        .await
        .expect("the reports are readable");
    assert_eq!(
        faults.len(),
        1,
        "one fault, however many browsers threw it: {faults:?}"
    );
    let (source, kind, title, occurrences) = &faults[0];
    assert_eq!(source, "browser");
    assert_eq!(kind, "browser.error");
    assert_eq!(*occurrences, 3, "every repeat is counted");
    assert!(title.starts_with("[browser] TypeError"), "{title}");

    let filings = queued::<FileErrorReport>(&mut connection).await;
    assert_eq!(filings.len(), 1, "one fault is one filing");
    let tracker = FakeTracker::new(Answer::Accept);
    Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    )
    .file(filings[0].clone())
    .await
    .expect("filing must succeed");

    let created = tracker.state().created.clone();
    assert_eq!(created.len(), 1, "one GitHub issue");
    let body = &created[0].body;
    assert!(
        body.contains("src/boom.ts:3:"),
        "the stack is filed against source, through the build's map: {body}"
    );
    assert!(body.contains("| Build | `1.4.0` |"), "{body}");
    assert!(
        body.contains("Chrome/141.0"),
        "the browser comes from the request: {body}"
    );
    assert!(
        !body.contains("never-sent"),
        "a page's query never travels: {body}"
    );
}

#[tokio::test]
async fn invented_browser_faults_never_take_the_issue_slots_server_faults_need() {
    let Some((_database, pool)) = database("reporting_flow browser bounds").await else {
        return;
    };
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());
    let router = reporting_routes(
        &pool,
        &credentials,
        &limiter(),
        SourceMaps::none(),
        "http://127.0.0.1:9/",
    );
    let mut connection = pool.get().await.expect("a connection");

    let count = async |connection: &mut AsyncPgConnection| -> i64 {
        error_reports::table
            .count()
            .get_result(connection)
            .await
            .expect("the reports are countable")
    };

    // One client may introduce three new faults an hour; the fourth is
    // dropped, though it is answered the same.
    for index in 0..4 {
        let (status, _body) = post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            "203.0.113.1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    assert_eq!(
        count(&mut connection).await,
        3,
        "a client's share of new faults"
    );

    // Every browser together may introduce five; a second address reaches
    // the cap, and a third finds it taken.
    for (index, address) in [
        (10, "203.0.113.2"),
        (11, "203.0.113.2"),
        (12, "203.0.113.3"),
    ] {
        let (status, _body) = post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            address,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    assert_eq!(
        count(&mut connection).await,
        i64::from(DEFAULT_NEW_BROWSER_FAULTS),
        "the window's cap across every browser"
    );

    // A fault already known is only ever counted, cap or no cap.
    let (status, _body) = post_from(
        &router,
        "/reporting/errors",
        &invented_fault(0),
        "203.0.113.4",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let repeated: i64 = error_reports::table
        .filter(error_reports::kind.eq("browser.error"))
        .select(diesel::dsl::max(error_reports::occurrences))
        .first::<Option<i64>>(&mut connection)
        .await
        .expect("the counts are readable")
        .unwrap_or_default();
    assert_eq!(repeated, 2, "the known fault was counted");

    // The starvation case: with every browser filing queued, a server fault
    // still has issue slots left in the hour.
    const { assert!((DEFAULT_NEW_BROWSER_FAULTS as i64) < MAX_ISSUES_PER_WINDOW) };
    let outcome = record(
        &mut connection,
        &Report::new(
            Source::Server,
            "http.request.failed",
            "the database refused",
        ),
    )
    .await
    .expect("a server fault records");
    assert_eq!(outcome, Outcome::Queued, "the server's fault is filed");
}

/// A stored report: its id, kind, account, reply address, and state.
type StoredReport = (Uuid, String, Option<Uuid>, Option<String>, String);

/// What the fake Cloudflare was asked, by secret and token.
type SiteverifyLog = Arc<Mutex<Vec<(String, String)>>>;

/// A Cloudflare `siteverify` on loopback, which accepts [`GOOD_SECRET`] alone
/// and, with it, [`GOOD_TOKEN`] alone.
async fn fake_siteverify(log: SiteverifyLog) -> String {
    async fn siteverify(State(log): State<SiteverifyLog>, body: String) -> axum::Json<JsonValue> {
        let fields: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let field = |wanted: &str| {
            fields
                .iter()
                .find(|(name, _value)| name == wanted)
                .map(|(_name, value)| value.clone())
                .unwrap_or_default()
        };
        let (secret, token) = (field("secret"), field("response"));
        log.lock()
            .expect("unpoisoned")
            .push((secret.clone(), token.clone()));

        if secret != GOOD_SECRET {
            return axum::Json(
                json!({ "success": false, "error-codes": ["invalid-input-secret"] }),
            );
        }
        if token != GOOD_TOKEN {
            return axum::Json(
                json!({ "success": false, "error-codes": ["invalid-input-response"] }),
            );
        }
        axum::Json(json!({ "success": true, "error-codes": [] }))
    }

    let app = Router::new()
        .route("/turnstile/v0/siteverify", post(siteverify))
        .with_state(log);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback must bind");
    let address = listener.local_addr().expect("a bound address");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("the fake Cloudflare serves");
    });
    format!("http://{address}/turnstile/v0/siteverify")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one narrative: a signed-in bug report and a stranger's feedback, from the form to the issue"
)]
async fn a_bug_report_becomes_its_own_issue_and_names_only_the_account() {
    let Some(database) = TestDatabase::create("reporting_flow user reports").await else {
        return;
    };
    let pool = database.pool().await;
    let harness = Harness::boot(&database).await;
    let config = deployment_config();
    let log = SiteverifyLog::default();
    let siteverify = fake_siteverify(Arc::clone(&log)).await;
    let credentials = credentials_store(&pool, &config, &siteverify, Some(GOOD_SECRET)).await;
    let router = reporting_routes(
        &pool,
        &credentials,
        &limiter(),
        SourceMaps::none(),
        &siteverify,
    );
    let mut connection = pool.get().await.expect("a connection");

    // A staff channel listening for reports, to see the news go out with the row.
    let channel = Uuid::new_v4();
    diesel::sql_query(format!(
        "INSERT INTO staff_channels (id, name, kind, shown_address, event_types) \
         VALUES ('{channel}', 'Support', 'slack', 'https://hooks.slack.com/services/T/B/…', \
         ARRAY['user_report.submitted'])"
    ))
    .execute(&mut connection)
    .await
    .expect("a channel is stored");

    // Someone signed in reports a bug; no Turnstile is asked for.
    let email = format!("reporter-{}@example.com", Uuid::new_v4());
    let session = register(&harness.router, &email).await;
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &json!({
            "kind": "bug",
            "message": "Saving the settings does nothing.\nI clicked Save twice.",
            "page": "/settings/profile",
            "build": "1.4.0",
            "email": "ignored-for-an-account@example.com",
        }),
        "198.51.100.20",
        Some(&session),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let bug: Uuid = body["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the report's id");
    assert!(
        log.lock().expect("unpoisoned").is_empty(),
        "a signed-in report never asks Cloudflare"
    );

    // Someone not signed in sends feedback, with an address for a reply.
    let feedback = json!({
        "kind": "feedback",
        "message": "Love it. Ping me at fan@example.com when dark mode ships.",
        "page": "/pricing",
        "email": "Fan@Example.com",
        "turnstile_token": GOOD_TOKEN,
    });
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &feedback,
        "198.51.100.21",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let praise: Uuid = body["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the report's id");

    // Without a token, or with one Cloudflare refuses, nothing is stored.
    let mut tokenless = feedback.clone();
    tokenless["turnstile_token"] = JsonValue::Null;
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &tokenless,
        "198.51.100.22",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "turnstile_required");
    let mut forged = feedback.clone();
    forged["turnstile_token"] = json!("a-token-a-script-made-up");
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &forged,
        "198.51.100.22",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "turnstile_failed");
    let (status, _body) = post_from(
        &router,
        "/reporting/user-reports",
        &json!({ "kind": "bug", "message": "   ", "turnstile_token": GOOD_TOKEN }),
        "198.51.100.22",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an empty report is refused before Turnstile"
    );

    // The rows: the account for the bug, the typed address for the feedback.
    let rows: Vec<StoredReport> = user_reports::table
        .order(user_reports::created_at.asc())
        .select((
            user_reports::id,
            user_reports::kind,
            user_reports::user_id,
            user_reports::reply_email,
            user_reports::state,
        ))
        .load(&mut connection)
        .await
        .expect("the reports are readable");
    assert_eq!(
        rows.len(),
        2,
        "two reports stored, the refused ones not: {rows:?}"
    );
    assert_eq!(rows[0].0, bug);
    assert!(rows[0].2.is_some(), "the bug names its account");
    assert_eq!(rows[0].3, None, "an account's reply goes to the account");
    assert_eq!(rows[1].0, praise);
    assert_eq!(rows[1].2, None);
    assert_eq!(rows[1].3.as_deref(), Some("fan@example.com"));
    assert!(rows.iter().all(|row| row.4 == "queued"));
    let account = rows[0].2.expect("the bug's account");

    // Each was news to the channel, in the transaction that stored it.
    let announced: Vec<String> = staff_channel_deliveries::table
        .filter(staff_channel_deliveries::staff_channel_id.eq(channel))
        .select(staff_channel_deliveries::event_type)
        .load(&mut connection)
        .await
        .expect("the deliveries are readable");
    assert_eq!(announced, vec!["user_report.submitted"; 2]);

    // Each is filed as an issue of its own, and a repeated delivery files
    // nothing more.
    let filings = queued::<FileUserReport>(&mut connection).await;
    assert_eq!(filings.len(), 2, "one filing per report");
    let tracker = FakeTracker::new(Answer::Accept);
    let filer = Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    );
    for filing in &filings {
        filer
            .file_user_report(*filing)
            .await
            .expect("filing must succeed");
        filer
            .file_user_report(*filing)
            .await
            .expect("a repeated delivery must succeed");
    }

    let created = tracker.state().created.clone();
    assert_eq!(
        created.len(),
        2,
        "two reports, two issues, however often each job ran"
    );
    assert_eq!(
        created[0].title,
        "[bug] Saving the settings does nothing. I clicked Save twice."
    );
    assert_eq!(created[0].labels, vec!["bug".to_owned()]);
    assert!(
        created[0]
            .body
            .contains(&format!("| Account | `{account}` |"))
    );
    assert!(
        created[0].body.contains(&bug.to_string()),
        "the id finds a lost filing"
    );
    assert_eq!(created[1].labels, vec!["feedback".to_owned()]);
    assert!(created[1].body.contains("| Account | `Not signed in` |"));
    for issue in &created {
        assert!(
            !issue.body.contains(&email),
            "an account's address reached an issue"
        );
        assert!(
            !issue.body.contains("example.com"),
            "an address reached an issue: {}",
            issue.body
        );
    }

    let standing: Vec<(String, Option<i64>)> = user_reports::table
        .order(user_reports::created_at.asc())
        .select((user_reports::state, user_reports::issue_number))
        .load(&mut connection)
        .await
        .expect("the reports are readable");
    assert_eq!(
        standing,
        vec![
            ("filed".to_owned(), Some(101)),
            ("filed".to_owned(), Some(102))
        ]
    );
}

#[tokio::test]
async fn a_report_whose_filing_may_have_happened_adopts_the_issue_it_finds() {
    let Some((_database, pool)) = database("reporting_flow user report adopt").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    let report = anubis::reporting::NewUserReport::new(
        anubis::reporting::UserReportKind::Bug,
        "The export button spins forever.",
    )
    .expect("a report says something");
    let id = anubis::reporting::submit_user_report(&mut connection, &report)
        .await
        .expect("the report is stored");
    let filing = queued::<FileUserReport>(&mut connection).await.remove(0);

    // An earlier attempt reached GitHub and died before it recorded anything.
    diesel::update(user_reports::table.find(id))
        .set(user_reports::create_unconfirmed.eq(true))
        .execute(&mut connection)
        .await
        .expect("the row is markable");

    let tracker = FakeTracker::new(Answer::Accept);
    tracker.state().orphan = Some(FiledIssue {
        number: 88,
        url: "https://github.com/o/r/issues/88".to_owned(),
    });
    Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    )
    .file_user_report(filing)
    .await
    .expect("the retry must succeed");

    assert!(tracker.state().created.is_empty(), "nothing filed twice");
    let issue: Option<i64> = user_reports::table
        .find(id)
        .select(user_reports::issue_number)
        .first(&mut connection)
        .await
        .expect("the report is readable");
    assert_eq!(issue, Some(88));
}

#[tokio::test]
async fn a_report_the_window_drops_never_spends_its_clients_share() {
    let Some((_database, pool)) = database("reporting_flow window before client").await else {
        return;
    };
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());
    let router = reporting_routes(
        &pool,
        &credentials,
        &limiter(),
        SourceMaps::none(),
        "http://127.0.0.1:9/",
    );
    let mut connection = pool.get().await.expect("a connection");
    let count = async |connection: &mut AsyncPgConnection| -> i64 {
        error_reports::table
            .count()
            .get_result(connection)
            .await
            .expect("the reports are countable")
    };

    // Other visitors fill the window.
    for index in 0..5 {
        let address = format!("203.0.113.{}", 10 + index);
        post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            &address,
            None,
        )
        .await;
    }
    assert_eq!(
        count(&mut connection).await,
        i64::from(DEFAULT_NEW_BROWSER_FAULTS)
    );

    // A visitor whose new faults the full window turns away...
    for index in 100..103 {
        post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            "203.0.113.1",
            None,
        )
        .await;
    }
    assert_eq!(
        count(&mut connection).await,
        i64::from(DEFAULT_NEW_BROWSER_FAULTS)
    );

    // ...still has its whole share once the window moves on.
    diesel::sql_query("UPDATE error_reports SET first_seen_at = now() - interval '2 hours'")
        .execute(&mut connection)
        .await
        .expect("the window can be moved on");
    for index in 200..203 {
        post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            "203.0.113.1",
            None,
        )
        .await;
    }
    assert_eq!(
        count(&mut connection).await,
        i64::from(DEFAULT_NEW_BROWSER_FAULTS) + 3,
        "the visitor the window turned away kept its share"
    );
}

#[tokio::test]
async fn the_window_holds_exactly_when_new_faults_arrive_together() {
    let Some((_database, pool)) = database("reporting_flow admission lock").await else {
        return;
    };
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());
    let router = reporting_routes(
        &pool,
        &credentials,
        &limiter(),
        SourceMaps::none(),
        "http://127.0.0.1:9/",
    );

    // Twenty strangers, each with a fault nobody has seen, all at once.
    let sent: Vec<_> = (0..20)
        .map(|index| {
            let router = router.clone();
            tokio::spawn(async move {
                let address = format!("198.51.100.{}", 100 + index);
                post_from(
                    &router,
                    "/reporting/errors",
                    &invented_fault(index),
                    &address,
                    None,
                )
                .await
            })
        })
        .collect();
    for request in sent {
        let (status, _body) = request.await.expect("the request ran");
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    let mut connection = pool.get().await.expect("a connection");
    let recorded: i64 = error_reports::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("the reports are countable");
    assert_eq!(
        recorded,
        i64::from(DEFAULT_NEW_BROWSER_FAULTS),
        "decided under a lock, so none passed a count another was about to change"
    );
}

#[tokio::test]
async fn an_application_sets_its_own_caps_and_mounts_the_error_intake_alone() {
    let Some((_database, pool)) = database("reporting_flow configured caps").await else {
        return;
    };
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());
    let intake = Intake::builder(pool.clone(), &credentials, &limiter())
        .new_browser_faults_per_hour(8)
        .new_faults_per_client_per_hour(1)
        .build();
    let router = Router::new().nest("/reporting", anubis::reporting::errors_router(intake));

    for index in 0..3 {
        post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            "203.0.113.9",
            None,
        )
        .await;
    }
    for index in 10..20 {
        let address = format!("203.0.113.{index}");
        post_from(
            &router,
            "/reporting/errors",
            &invented_fault(index),
            &address,
            None,
        )
        .await;
    }

    let mut connection = pool.get().await.expect("a connection");
    let recorded: i64 = error_reports::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("the reports are countable");
    assert_eq!(
        recorded, 8,
        "one from the first client, then the window's eight"
    );

    let (status, _body) = post_from(
        &router,
        "/reporting/user-reports",
        &json!({ "kind": "bug", "message": "Is this here?" }),
        "203.0.113.30",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an application with its own feedback form serves no second one"
    );
}

#[tokio::test]
#[should_panic(expected = "more than every browser together")]
async fn a_client_share_above_the_window_is_a_composition_mistake() {
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;

    // Built, never connected: the mistake is refused before a query is sent.
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new("postgres://unused");
    let pool = Pool::builder(manager)
        .build()
        .expect("a pool is built without connecting");
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());

    let _intake = Intake::builder(pool, &credentials, &limiter())
        .new_browser_faults_per_hour(2)
        .new_faults_per_client_per_hour(3)
        .build();
}

#[tokio::test]
async fn a_report_that_is_no_fault_of_the_applications_is_answered_and_never_counted() {
    let Some((_database, pool)) = database("reporting_flow left out").await else {
        return;
    };
    let credentials = anubis::credentials::Credentials::from_config(&deployment_config());
    let router = reporting_routes(
        &pool,
        &credentials,
        &limiter(),
        SourceMaps::none(),
        "http://127.0.0.1:9/",
    );

    for left_out in [
        json!({
            "kind": "error",
            "message": "TypeError: x is null",
            "stack": "TypeError: x is null\n    at c (chrome-extension://abc/content.js:1:2)",
        }),
        json!({
            "kind": "rejection",
            "message": "Object Not Found Matching Id:3, MethodName:update, ParamCount:4",
        }),
        json!({
            "kind": "rejection",
            "message": "HTTPError: Request failed with status code 403 Forbidden: GET https://x/y",
        }),
    ] {
        let (status, _body) = post_from(
            &router,
            "/reporting/errors",
            &left_out,
            "198.51.100.60",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    let mut connection = pool.get().await.expect("a connection");
    let recorded: i64 = error_reports::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("the reports are countable");
    assert_eq!(recorded, 0);
}

#[tokio::test]
async fn a_nul_a_stranger_sends_is_stored_rather_than_failing_every_retry() {
    let Some((_database, pool)) = database("reporting_flow nul").await else {
        return;
    };
    let config = deployment_config();
    let log = SiteverifyLog::default();
    let siteverify = fake_siteverify(Arc::clone(&log)).await;
    let credentials = credentials_store(&pool, &config, &siteverify, Some(GOOD_SECRET)).await;
    let router = reporting_routes(
        &pool,
        &credentials,
        &limiter(),
        SourceMaps::none(),
        &siteverify,
    );

    let (status, body) = post_from(
        &router,
        "/reporting/errors",
        &json!({ "kind": "error", "message": "SyntaxError: Unexpected token \u{0} in JSON" }),
        "198.51.100.40",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &json!({
            "kind": "bug",
            "message": "I pasted this: \u{0}",
            "page": "/x\u{0}",
            "turnstile_token": GOOD_TOKEN,
        }),
        "198.51.100.40",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let mut connection = pool.get().await.expect("a connection");
    let faults: i64 = error_reports::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("the faults are countable");
    let message: String = user_reports::table
        .select(user_reports::message)
        .first(&mut connection)
        .await
        .expect("the report was stored");
    assert_eq!(faults, 1, "the browser's fault was recorded");
    assert_eq!(message, "I pasted this: \u{FFFD}");
}

#[tokio::test]
async fn a_worker_without_the_report_filer_leaves_reports_waiting() {
    let Some((_database, pool)) = database("reporting_flow user report queue").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");
    let report = anubis::reporting::NewUserReport::new(
        anubis::reporting::UserReportKind::Bug,
        "The report must wait for a filer.",
    )
    .expect("a report says something");
    anubis::reporting::submit_user_report(&mut connection, &report)
        .await
        .expect("the report is stored");

    // A worker an application wired before user reports existed: the fault
    // filer alone, which must not claim, and so dead-letter, a report.
    let tracker = FakeTracker::new(Answer::Accept);
    let filer = Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    );
    let worker = anubis::jobs::Worker::builder(pool.clone())
        .poll_interval(std::time::Duration::from_millis(50))
        .register(move |job: FileErrorReport| {
            let filer = filer.clone();
            async move { filer.file(job).await }
        })
        .build();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(worker.run(async move {
        let _stopped = stopped.await;
    }));
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let _sent = stop.send(());
    running.await.expect("the worker stops");

    let waiting: i64 = jobs::table
        .filter(jobs::kind.eq(FileUserReport::KIND))
        .count()
        .get_result(&mut connection)
        .await
        .expect("the queue is readable");
    let dead: i64 = anubis::schema::dead_jobs::table
        .count()
        .get_result(&mut connection)
        .await
        .expect("the dead jobs are readable");
    assert_eq!(waiting, 1, "the report waits for a worker that can file it");
    assert_eq!(dead, 0);
}

#[tokio::test]
async fn a_tracker_outage_retries_a_report_and_a_refusal_is_recorded() {
    let Some((_database, pool)) = database("reporting_flow user report outage").await else {
        return;
    };
    let mut connection = pool.get().await.expect("a connection");

    let report = anubis::reporting::NewUserReport::new(
        anubis::reporting::UserReportKind::Feedback,
        "More regions, please.",
    )
    .expect("a report says something");
    let id = anubis::reporting::submit_user_report(&mut connection, &report)
        .await
        .expect("the report is stored");
    let filing = queued::<FileUserReport>(&mut connection).await.remove(0);

    let tracker = FakeTracker::new(Answer::Unavailable);
    let filer = Filer::new(
        pool.clone(),
        Arc::<FakeTracker>::clone(&tracker),
        "the suite",
    );
    filer
        .file_user_report(filing)
        .await
        .expect_err("an outage fails the job, which is what retries it");

    tracker.state().answer = Answer::NotConfigured;
    filer
        .file_user_report(filing)
        .await
        .expect("nothing configured is not a job failure");
    let (state, failure): (String, Option<String>) = user_reports::table
        .find(id)
        .select((user_reports::state, user_reports::failure))
        .first(&mut connection)
        .await
        .expect("the report is readable");
    assert_eq!(
        state, "unconfigured",
        "the report is kept though nothing files it"
    );
    assert!(failure.is_some_and(|text| text.contains("No issue tracker")));
}

#[tokio::test]
async fn a_stranger_cannot_report_without_a_working_turnstile_and_an_account_still_can() {
    let Some(database) = TestDatabase::create("reporting_flow turnstile").await else {
        return;
    };
    let pool = database.pool().await;
    let harness = Harness::boot(&database).await;
    let log = SiteverifyLog::default();
    let siteverify = fake_siteverify(Arc::clone(&log)).await;
    let stranger = json!({
        "kind": "bug",
        "message": "The page is blank.",
        "turnstile_token": GOOD_TOKEN,
    });

    // No secret stored: strangers are refused, accounts are not.
    let config = deployment_config();
    let unset = credentials_store(&pool, &config, &siteverify, None).await;
    let router = reporting_routes(&pool, &unset, &limiter(), SourceMaps::none(), &siteverify);
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &stranger,
        "198.51.100.30",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "turnstile_unconfigured");
    let session = register(
        &harness.router,
        &format!("member-{}@example.com", Uuid::new_v4()),
    )
    .await;
    let (status, _body) = post_from(
        &router,
        "/reporting/user-reports",
        &stranger,
        "198.51.100.30",
        Some(&session),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "an account's report needs no Turnstile"
    );
    drop(unset);

    // A secret Cloudflare refuses: strangers are refused, and the credential
    // is recorded as refused, which is what warns operators.
    let wrong = credentials_store(&pool, &config, &siteverify, Some("a-pasted-typo")).await;
    let router = reporting_routes(&pool, &wrong, &limiter(), SourceMaps::none(), &siteverify);
    let (status, body) = post_from(
        &router,
        "/reporting/user-reports",
        &stranger,
        "198.51.100.31",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "turnstile_unavailable");
    let refusal: Option<String> = anubis::schema::credentials::table
        .filter(anubis::schema::credentials::name.eq(anubis::credentials::TURNSTILE_SECRET_KEY))
        .select(anubis::schema::credentials::refusal)
        .first(&mut pool.get().await.expect("a connection"))
        .await
        .expect("the credential is stored");
    assert!(
        refusal.is_some_and(|words| words.contains("invalid-input-secret")),
        "Cloudflare's refusal is recorded against the secret",
    );

    // The credential's own check tells a good secret from a bad one.
    assert!(matches!(
        wrong
            .verify(anubis::credentials::TURNSTILE_SECRET_KEY)
            .await,
        Ok(Verdict::Refused(_))
    ));
}
