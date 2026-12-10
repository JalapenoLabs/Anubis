//! Turning the application's own failures into de-duplicated tracker issues.
//!
//! Anything that means "the system failed, crashed, or did not behave as it
//! should" becomes a [`Report`]: a `500`, a panic, an `ERROR` log line, a
//! browser that crashed rendering a page, a background pass that fell over, a
//! credential a vendor refused. Every report is counted against a fingerprint
//! in the `error_reports` table, and a fingerprint becomes **one** issue in the
//! tracker the application configured, however often it recurs.
//!
//! People write in through the same tracker: feedback and bug reports, kept in
//! `user_reports` and each filed as an issue of its own (see
//! [`submit_user_report`]).
//!
//! # The pieces
//!
//! | Piece | What it does |
//! |---|---|
//! | [`Report`] | One occurrence: a source, a kind, a summary, facts, a detail. Redacted and clipped as it is built. |
//! | [`record`] | Counts an occurrence and, in the same transaction, queues the filing job when one is due. |
//! | [`Reporter`] | A cheap, non-blocking handle for code that cannot await: a panic hook, a tracing layer. |
//! | [`Inbox`] | The task that drains a [`Reporter`] into [`record`]. |
//! | [`Filer`] | Runs [`FileErrorReport`] jobs against a [`Tracker`]. Register it on a [`crate::jobs::Worker`]. |
//! | [`Tracker`] | The seam: where issues go. [`github::GitHub`] is one implementation. |
//! | [`ErrorLayer`], [`install_panic_hook`], [`instrument`] | Capture: `ERROR` events, panics, and `500`s nobody logged. |
//! | [`errors_router`], [`user_reports_router`], [`Intake`] | `POST /reporting/errors` for a browser's faults and `POST /reporting/user-reports` for people's reports, mountable apart. |
//! | [`SourceMaps`] | The frontend build's source maps, which map a browser's stack back to source before it is fingerprinted. |
//! | [`turnstile::Turnstile`] | Verifies the Cloudflare Turnstile token a report from someone not signed in carries. |
//! | [`submit_user_report`], [`FileUserReport`] | Stores a person's report and files it, through the same [`Tracker`]. |
//!
//! # Wiring an application
//!
//! ```ignore
//! let (reporter, inbox) = anubis::reporting::Reporter::new(Source::Server);
//! anubis::telemetry::init_with_reporting(&config, &reporter)?;
//! anubis::reporting::install_panic_hook(reporter.clone());
//!
//! // ...once the pool exists:
//! tokio::spawn(inbox.run(pool.clone(), shutdown));
//! let app = anubis::reporting::instrument(app, reporter.clone());
//!
//! // ...the routes browsers and people report through:
//! let intake = Intake::builder(pool.clone(), &credentials, &rate_limit)
//!     .source_maps(SourceMaps::open(&source_maps_dir)?)
//!     .build();
//! let app = app.nest(
//!     "/reporting",
//!     anubis::reporting::errors_router(intake.clone())
//!         .merge(anubis::reporting::user_reports_router(intake)),
//! );
//!
//! // ...and on the job worker, in one process only:
//! let filer = Filer::new(pool.clone(), Arc::new(GitHub::new(credentials)), "My product");
//! worker
//!     .register({
//!         let filer = filer.clone();
//!         move |job: FileErrorReport| {
//!             let filer = filer.clone();
//!             async move { filer.file(job).await }
//!         }
//!     })
//!     .register(move |job: FileUserReport| {
//!         let filer = filer.clone();
//!         async move { filer.file_user_report(job).await }
//!     })
//! ```
//!
//! # Never in the way
//!
//! Reporting must not make a failure worse. [`Reporter::report`] never blocks
//! and never fails: it hands the report to a bounded channel and drops it, with
//! a count, when the channel is full. Recording is one upsert. Filing is a
//! durable job that runs later, so a tracker outage costs a delay rather than a
//! request, and the tracker is never called on a request path.
//!
//! # One issue per fault
//!
//! The policy is QA Platform's, which was tested there first:
//!
//! - **The first occurrence files.** The fingerprint has no row, so the claim
//!   that inserts it queues a filing.
//! - **Recurrences are counted, not filed.** The row's lock serializes the
//!   count, so a burst cannot file twice.
//! - **An open issue is rechecked at most hourly.** The recheck asks the
//!   tracker whether it is still open; when it is, and there were occurrences
//!   since it last heard, it comments once with the count. When somebody closed
//!   it, the fault came back after being called fixed, and a fresh issue is
//!   filed that names the closed one. Closed issues are never reopened.
//! - **Failures retry on a backoff**, measured from the last call, so an outage
//!   during a hot loop is not a call per occurrence.
//! - **At most [`MAX_ISSUES_PER_WINDOW`] issues an hour**, reserved under an
//!   advisory lock so a burst of distinct faults cannot all pass a count they
//!   all read at once. A withheld fault is still counted.
//!
//! # Not reporting itself
//!
//! Everything in this module logs under the `anubis::reporting` target, and
//! [`ErrorLayer`] ignores that target and the job worker's lines about
//! [`FileErrorReport`] and [`FileUserReport`]. Without that, a tracker outage
//! would file issues about failing to file issues.

mod browser;
mod capture;
mod filing;
mod fingerprint;
pub mod github;
mod issue;
mod redact;
mod routes;
mod source_maps;
mod store;
pub mod turnstile;
mod user_reports;

use std::collections::HashSet;
use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::db::DbPool;

#[doc(inline)]
pub use capture::{ErrorLayer, install_panic_hook, instrument, report_as};
#[doc(inline)]
pub use filing::{
    FileErrorReport, FiledIssue, Filer, NewIssue, Tracker, TrackerError, TrackerFuture,
};
#[doc(inline)]
pub use fingerprint::{FINGERPRINT_CHARS, fingerprint, normalize, significant_frames};
#[doc(inline)]
pub use issue::{clip, title};
#[doc(inline)]
pub use redact::{
    InvalidSecretPattern, Redaction, SecretPattern, redact, register_secret_patterns,
};
// The staff channels mask a structured payload's secret-named values with it.
pub(crate) use redact::is_secret_name;
// The request span logs a query only as this masks it.
pub(crate) use redact::redact_query;
#[doc(inline)]
pub use routes::{
    DEFAULT_NEW_BROWSER_FAULTS, DEFAULT_NEW_FAULTS_PER_CLIENT, Intake, IntakeBuilder,
    TURNSTILE_FAILED, TURNSTILE_REQUIRED, TURNSTILE_UNAVAILABLE, TURNSTILE_UNCONFIGURED,
    errors_router, user_reports_router,
};
#[doc(inline)]
pub use source_maps::{
    MAX_FRAMES_PER_REPORT, MAX_PARSED_MAPS, MAX_SCRIPTS_PER_REPORT, PARSE_WAIT, SourceMaps,
};
#[doc(inline)]
pub use store::{
    ErrorReport, MAX_ISSUES_PER_WINDOW, Outcome, State, new_since, recent, record, seen,
};
#[doc(inline)]
pub use user_reports::{
    FileUserReport, InvalidUserReport, NewUserReport, USER_REPORT_LIMIT, UserReport,
    UserReportKind, UserReportState, recent_user_reports, submit_user_report,
};

/// Longest summary a report keeps, in characters.
///
/// A summary is one line read in a list. Five hundred is a long sentence and a
/// short stack line, and keeps a stranger's message from becoming a page.
pub const SUMMARY_LIMIT: usize = 500;

/// Longest signature a report keeps, in characters.
///
/// Normalized and hashed rather than read, so it only has to be long enough to
/// tell two faults apart: a message and a few frames.
pub const SIGNATURE_LIMIT: usize = 2_000;

/// Longest fact value a report keeps, in characters.
///
/// A path, a user agent, a request id. Three hundred covers every honest one.
pub const FACT_LIMIT: usize = 300;

/// Most facts one report carries.
///
/// A table in an issue, read by a person. Twenty rows is already a lot.
pub const MAX_FACTS: usize = 20;

/// Longest detail a report keeps, in characters.
///
/// A stack or a backtrace. The issue body quotes the same amount, so storing
/// more would keep text nobody can see.
pub const DETAIL_LIMIT: usize = 8_000;

/// Most facts a [`Reporter`] adds to every report it files.
///
/// A reporter's facts are always kept, so they take their room from each
/// report's own: five leaves a report fifteen rows of its own, which is more
/// than any one fault needs. The build and the deployment's revision are the
/// two an application is expected to add.
pub const MAX_REPORTER_FACTS: usize = 5;

/// The request span field naming the source a request's faults are filed
/// under, when its routes named one through [`report_as`].
pub(crate) const SOURCE_FIELD: &str = "reporting.source";

/// How many reports a [`Reporter`] holds before it starts dropping them.
///
/// The channel between a panic hook or a log line and the database. A thousand
/// is minutes of a pathological loop, and the loop's later occurrences would
/// only have counted against the same fingerprint anyway.
const INBOX_CAPACITY: usize = 1_024;

/// Most request ids [`Reporter`] remembers as having logged an error.
///
/// The memory [`instrument`] reads to tell a `500` that was explained from one
/// that was not. Entries leave when their response does; this bound only
/// matters if responses stopped leaving, and then forgetting is the safe
/// failure, because it costs one extra report rather than unbounded memory.
const MAX_FLAGGED_REQUESTS: usize = 4_096;

/// Which part of the application noticed.
///
/// An enum rather than a string because it is half of every fingerprint, and a
/// typo would silently split one fault into two. **A stored name never
/// changes**: it is hashed into every fingerprint recorded under it, so
/// renaming one would file every open fault from that source again.
///
/// Non-exhaustive, because an application grows new halves: match it with a
/// wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Source {
    /// The process serving requests, including its background jobs.
    Server,
    /// A browser running the frontend, reported to the server.
    Browser,
    /// A process doing background work of its own, such as a rating worker.
    Worker,
    /// A request to an MCP endpoint: a connected client acting for a person,
    /// rather than the person's browser. [`crate::mcp::router`] marks its
    /// requests so through [`report_as`].
    Mcp,
    /// A proxy carrying a sandboxed process's outbound requests, such as the
    /// one between a rating worker's model and the model's vendor.
    Egress,
}

impl Source {
    /// Every source.
    const ALL: [Self; 5] = [
        Self::Server,
        Self::Browser,
        Self::Worker,
        Self::Mcp,
        Self::Egress,
    ];

    /// The name stored on the row and shown in an issue title.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Browser => "browser",
            Self::Worker => "worker",
            Self::Mcp => "mcp",
            Self::Egress => "egress",
        }
    }

    /// The source a stored name stands for, or `None` for a name no source
    /// has.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_str() == name)
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One labelled value in a report, rendered as a table row in its issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    /// What the value is, written by the application rather than the failure.
    pub label: String,
    /// The value, redacted and clipped.
    pub value: String,
}

/// What an issue is rendered from: the latest occurrence, already redacted.
///
/// Stored as the row's `sample`, so the filing job reads it back rather than
/// carrying it in its own payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sample {
    /// One line: what happened.
    pub summary: String,
    /// Labelled values, in the order they were given.
    pub facts: Vec<Fact>,
    /// A stack, a backtrace, or anything else worth quoting verbatim.
    pub detail: String,
}

/// One occurrence of something that went wrong, on its way to an issue.
///
/// **Redacted and clipped as it is built.** Every text a report holds passes
/// through [`redact`] and a length limit the moment it arrives, so there is no
/// path by which unmasked text reaches the database or the tracker, and no
/// caller has to remember to ask.
///
/// # Examples
/// ```
/// use anubis::reporting::{Report, Source};
///
/// let report = Report::new(Source::Server, "http.request.failed", "GET /x answered 500")
///     .signature("GET /x")
///     .fact("Request id", "6f0c...")
///     .detail("connection refused");
///
/// assert_eq!(report.summary(), "GET /x answered 500");
/// assert_eq!(report.fingerprint().len(), anubis::reporting::FINGERPRINT_CHARS);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    source: Source,
    kind: &'static str,
    summary: String,
    signature: String,
    subject: String,
    facts: Vec<Fact>,
    detail: String,
}

impl Report {
    /// Starts a report: where it came from, what kind of fault, and one line.
    ///
    /// `kind` is a dotted identifier from a fixed vocabulary, such as
    /// `http.request.failed`, and is `&'static str` on purpose: letting it be
    /// built from runtime data would put unbounded cardinality into every
    /// fingerprint. The signature defaults to the summary.
    #[must_use]
    pub fn new(source: Source, kind: &'static str, summary: impl AsRef<str>) -> Self {
        let summary = kept(summary.as_ref(), SUMMARY_LIMIT);
        Self {
            source,
            kind,
            signature: clip(&summary, SIGNATURE_LIMIT),
            summary,
            subject: String::new(),
            facts: Vec::new(),
            detail: String::new(),
        }
    }

    /// Sets what two occurrences of this fault have in common.
    ///
    /// Separate from the summary because a summary is written to be read and a
    /// signature is written to be hashed. A summary naming a request id is
    /// useful; a fingerprint over one is a new issue every time. It is
    /// normalized before hashing, so ids and numbers in it do no harm.
    #[must_use]
    pub fn signature(mut self, signature: impl AsRef<str>) -> Self {
        self.signature = kept(signature.as_ref(), SIGNATURE_LIMIT);
        self
    }

    /// Names the one thing this fault is about, splitting it per thing.
    ///
    /// For a fault that is a different problem on each of several things, such
    /// as a credential a vendor refused: two refused credentials are two
    /// rotations, so they are two issues. Hashed as written rather than
    /// normalized, because normalization would mask the id that tells them
    /// apart. Most faults have no subject.
    #[must_use]
    pub fn about(mut self, subject: impl AsRef<str>) -> Self {
        self.subject = kept(subject.as_ref(), FACT_LIMIT);
        self
    }

    /// Adds a labelled value, rendered as a row in the issue's table.
    ///
    /// Past [`MAX_FACTS`] the fact is dropped: the table is read by a person.
    #[must_use]
    pub fn fact(mut self, label: impl Into<String>, value: impl AsRef<str>) -> Self {
        if self.facts.len() < MAX_FACTS {
            self.facts.push(Fact {
                label: label.into(),
                value: kept(value.as_ref(), FACT_LIMIT),
            });
        }
        self
    }

    /// Sets the text quoted verbatim in the issue, such as a stack.
    #[must_use]
    pub fn detail(mut self, detail: impl AsRef<str>) -> Self {
        self.detail = kept(detail.as_ref(), DETAIL_LIMIT);
        self
    }

    /// Which part of the application noticed.
    #[must_use]
    pub fn source(&self) -> Source {
        self.source
    }

    /// The dotted kind this report was filed under.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    /// The one line a person reads, redacted.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// The labelled values, redacted.
    #[must_use]
    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }

    /// The verbatim detail, redacted.
    #[must_use]
    pub fn detail_text(&self) -> &str {
        &self.detail
    }

    /// The fingerprint this report is counted against.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fingerprint(self.source, self.kind, &self.subject, &self.signature)
    }

    /// What its issue is rendered from.
    fn sample(&self) -> Sample {
        Sample {
            summary: self.summary.clone(),
            facts: self.facts.clone(),
            detail: self.detail.clone(),
        }
    }

    /// Appends a reporter's facts, which are kept whatever the report holds.
    ///
    /// The report's own last facts give way when it is full, because a
    /// reporter's are what every report from it must carry (the build it ran),
    /// and what gives way is the tail an event's fields fill. Room is made for
    /// all of them first, so a label the report states itself is still there
    /// afterwards: **the report's own fact wins**, because a report that names
    /// a build knows which build it means, as a browser's report names its
    /// bundle's rather than the server's.
    fn stamped(mut self, reporter_facts: &[Fact]) -> Self {
        self.facts
            .truncate(MAX_FACTS.saturating_sub(reporter_facts.len()));
        for fact in reporter_facts {
            if !self.facts.iter().any(|own| own.label == fact.label) {
                self.facts.push(fact.clone());
            }
        }
        self
    }
}

/// `text` as a report keeps it: redacted, clipped to `limit`, and storable.
///
/// Postgres refuses U+0000 in both `TEXT` and `JSONB`, so a NUL a failure
/// carried (a binary body parsed as JSON quotes one) would fail the insert
/// and lose the report. It becomes U+FFFD, which says something was there.
fn kept(text: &str, limit: usize) -> String {
    clip(&redact(text), limit).replace('\0', "\u{FFFD}")
}

/// Hands reports to the database without ever making the caller wait.
///
/// For code that cannot await or must not fail: a panic hook, a tracing layer,
/// a worker deep inside a pass. [`Reporter::report`] pushes onto a bounded
/// channel and returns; an [`Inbox`] drains it into [`record`]. Cheap to clone,
/// and every clone feeds the same inbox and carries the same
/// [facts](Reporter::with_fact).
#[derive(Clone)]
pub struct Reporter {
    inner: Arc<Inner>,
}

struct Inner {
    source: Source,
    /// `None` for a reporter that records nothing, such as in a test.
    sender: Option<mpsc::Sender<Report>>,
    /// Reports dropped because the inbox was full, announced by the inbox.
    dropped: AtomicU64,
    /// Requests that logged an error, so a `500` they answer is not reported
    /// a second time. See [`instrument`].
    flagged: Mutex<HashSet<String>>,
    /// Added to every report filed through any clone. See
    /// [`Reporter::with_fact`].
    facts: RwLock<Vec<Fact>>,
}

impl Inner {
    fn new(source: Source, sender: Option<mpsc::Sender<Report>>) -> Self {
        Self {
            source,
            sender,
            dropped: AtomicU64::new(0),
            flagged: Mutex::new(HashSet::new()),
            facts: RwLock::new(Vec::new()),
        }
    }
}

impl Reporter {
    /// A reporter for `source`, and the inbox that drains it.
    ///
    /// Spawn [`Inbox::run`] once the database pool exists. Reports made before
    /// then wait in the channel, which is what lets the reporter be created
    /// before telemetry is installed and the pool after it.
    #[must_use]
    pub fn new(source: Source) -> (Self, Inbox) {
        let (sender, receiver) = mpsc::channel(INBOX_CAPACITY);
        let reporter = Self {
            inner: Arc::new(Inner::new(source, Some(sender))),
        };

        (reporter.clone(), Inbox { receiver, reporter })
    }

    /// A reporter that records nothing, for tests and one-off tools.
    #[must_use]
    pub fn disabled(source: Source) -> Self {
        Self {
            inner: Arc::new(Inner::new(source, None)),
        }
    }

    /// Adds a labelled value to every report this reporter files.
    ///
    /// For what is true of the whole process rather than of one fault, such as
    /// the build it runs and the revision it was deployed as, so that a report
    /// the framework builds itself (an `ERROR` line, a panic, an unexplained
    /// `500`) carries it too:
    ///
    /// ```
    /// use anubis::reporting::{Reporter, Source};
    ///
    /// let (reporter, _inbox) = Reporter::new(Source::Server);
    /// let reporter = reporter
    ///     .with_fact("Build", "8fefac2")
    ///     .with_fact("Revision", "benchmark-00042-xyz");
    /// # drop(reporter);
    /// ```
    ///
    /// **The facts are held by the reporter, not by this handle**, so every
    /// clone carries them, including the clones already handed to
    /// [`ErrorLayer`] and [`install_panic_hook`]. Capture can be installed first
    /// thing, as it should be, and the build stamped once it has been read. A
    /// second fact under the same label replaces the first, and a report that
    /// states a fact under the same label itself keeps its own.
    ///
    /// A reporter's facts come after a report's own and are always kept: when
    /// a report is full, its own last facts give way. At most
    /// [`MAX_REPORTER_FACTS`]; past that a new label is dropped, with a
    /// warning. A report recorded straight through [`record`] never passes
    /// through a reporter, so it carries only the facts it was built with.
    #[must_use]
    pub fn with_fact(self, label: impl Into<String>, value: impl AsRef<str>) -> Self {
        let fact = Fact {
            label: label.into(),
            value: clip(&redact(value.as_ref()), FACT_LIMIT),
        };

        // Decided under the lock and told after it, because a subscriber that
        // reports what it logs would take the same lock to stamp the report.
        let refused = {
            let mut facts = self
                .inner
                .facts
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(held) = facts.iter_mut().find(|held| held.label == fact.label) {
                held.value = fact.value;
                None
            } else if facts.len() < MAX_REPORTER_FACTS {
                facts.push(fact);
                None
            } else {
                Some(fact.label)
            }
        };

        if let Some(label) = refused {
            tracing::warn!(
                reporting.fact = %label,
                reporting.limit = MAX_REPORTER_FACTS,
                "a reporter holds at most {{reporting.limit}} facts, so {{reporting.fact}} \
                 was not added",
            );
        }
        self
    }

    /// The source this process reports as.
    #[must_use]
    pub fn source(&self) -> Source {
        self.inner.source
    }

    /// Queues `report` to be recorded, and returns at once.
    ///
    /// Never blocks and never fails. A full inbox drops the report and counts
    /// it; the inbox says how many it lost once it catches up. It does not log
    /// here, because this is called from inside a tracing layer and a panic
    /// hook, and a log line from either is a report about a report.
    ///
    /// The reporter's [facts](Reporter::with_fact) are added on the way.
    pub fn report(&self, report: Report) {
        let Some(sender) = &self.inner.sender else {
            return;
        };

        let report = report.stamped(
            &self
                .inner
                .facts
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if sender.try_send(report).is_err() {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Remembers that `request_id` logged an error.
    fn flag_request(&self, request_id: &str) {
        let mut flagged = self
            .inner
            .flagged
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if flagged.len() >= MAX_FLAGGED_REQUESTS {
            flagged.clear();
        }
        flagged.insert(request_id.to_owned());
    }

    /// Forgets `request_id`, answering whether it had logged an error.
    fn take_flag(&self, request_id: &str) -> bool {
        self.inner
            .flagged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(request_id)
    }
}

impl Debug for Reporter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reporter")
            .field("source", &self.inner.source)
            .field("enabled", &self.inner.sender.is_some())
            .finish_non_exhaustive()
    }
}

/// Drains a [`Reporter`] into the database.
#[derive(Debug)]
pub struct Inbox {
    receiver: mpsc::Receiver<Report>,
    /// For the dropped count, which lives on the reporter it describes.
    reporter: Reporter,
}

impl Inbox {
    /// Records reports until `shutdown` resolves, then records what is queued.
    ///
    /// A report that cannot be recorded is logged and let go: the fault it
    /// describes already happened and was handled, and losing its count is
    /// better than retrying into a database that is the reason it failed.
    pub async fn run(mut self, pool: DbPool, shutdown: impl Future<Output = ()> + Send) {
        tokio::pin!(shutdown);

        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => break,
                received = self.receiver.recv() => match received {
                    Some(report) => self.store(&pool, &report).await,
                    None => return,
                },
            }
        }

        // A deploy should not lose the panic that may be why it is happening.
        while let Ok(report) = self.receiver.try_recv() {
            self.store(&pool, &report).await;
        }
    }

    async fn store(&self, pool: &DbPool, report: &Report) {
        let dropped = self.reporter.inner.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            tracing::warn!(
                reporting.dropped = dropped,
                "the error report inbox was full, so {{reporting.dropped}} reports were dropped",
            );
        }

        let mut connection = match pool.get().await {
            Ok(connection) => connection,
            Err(error) => {
                tracing::warn!(
                    error.message = %error,
                    report.kind = report.kind(),
                    "an error report could not reach the database: {{error.message}}",
                );
                return;
            }
        };

        if let Err(error) = record(&mut connection, report).await {
            tracing::warn!(
                error.message = %error,
                report.kind = report.kind(),
                "an error report could not be recorded: {{error.message}}",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Fact, MAX_FACTS, MAX_REPORTER_FACTS, Report, Reporter, Source};

    fn labelled(facts: &[Fact]) -> Vec<(&str, &str)> {
        facts
            .iter()
            .map(|fact| (fact.label.as_str(), fact.value.as_str()))
            .collect()
    }

    #[test]
    fn every_source_reads_back_from_the_name_it_is_stored_under() {
        // The three names faults were already counted under stay as they were:
        // each is hashed into every fingerprint recorded with it.
        assert_eq!(Source::Server.as_str(), "server");
        assert_eq!(Source::Browser.as_str(), "browser");
        assert_eq!(Source::Worker.as_str(), "worker");
        assert_eq!(Source::Mcp.as_str(), "mcp");
        assert_eq!(Source::Egress.as_str(), "egress");

        for source in Source::ALL {
            assert_eq!(Source::parse(source.as_str()), Some(source));
        }
        assert_eq!(Source::parse("Server"), None);
        assert_eq!(Source::parse("api"), None);
    }

    #[test]
    fn a_fact_added_later_reaches_every_clone_already_handed_out() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        // What the tracing layer and the panic hook hold, taken at boot.
        let captured = reporter.clone();
        let _reporter = reporter
            .with_fact("Build", "0000000")
            .with_fact("Revision", "benchmark-00041")
            .with_fact("Build", "8fefac2");

        captured.report(Report::new(Source::Server, "panic", "boom").fact("Thread", "main"));

        let report = inbox.receiver.try_recv().expect("the report is queued");
        assert_eq!(
            labelled(report.facts()),
            [
                ("Thread", "main"),
                ("Build", "8fefac2"),
                ("Revision", "benchmark-00041"),
            ],
            "a later fact under the same label replaces the first",
        );
    }

    #[test]
    fn a_reporter_holds_a_bounded_number_of_facts() {
        let (reporter, mut inbox) = Reporter::new(Source::Worker);
        let reporter = (0..=MAX_REPORTER_FACTS).fold(reporter, |reporter, index| {
            reporter.with_fact(format!("Fact {index}"), "value")
        });

        reporter.report(Report::new(Source::Worker, "panic", "boom"));

        let report = inbox.receiver.try_recv().expect("the report is queued");
        assert_eq!(report.facts().len(), MAX_REPORTER_FACTS);
    }

    #[test]
    fn a_reporters_facts_are_kept_when_a_report_is_full() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let reporter = reporter.with_fact("Build", "8fefac2");
        let full = (0..MAX_FACTS).fold(
            Report::new(Source::Server, "panic", "boom"),
            |report, index| report.fact(format!("Field {index}"), "value"),
        );

        reporter.report(full);

        let report = inbox.receiver.try_recv().expect("the report is queued");
        let facts = labelled(report.facts());
        assert_eq!(facts.len(), MAX_FACTS);
        assert_eq!(facts.last(), Some(&("Build", "8fefac2")));
        assert_eq!(
            facts[MAX_FACTS - 2],
            ("Field 18", "value"),
            "the report's own last fact gave way, not its first",
        );
    }

    #[test]
    fn a_report_that_states_a_fact_itself_keeps_its_own() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let reporter = reporter
            .with_fact("Build", "8fefac2")
            .with_fact("Revision", "benchmark-00042");

        // A browser's report names its bundle's build, which is not the
        // server's.
        reporter.report(
            Report::new(Source::Browser, "browser.uncaught", "boom").fact("Build", "abc1234"),
        );

        let report = inbox.receiver.try_recv().expect("the report is queued");
        assert_eq!(
            labelled(report.facts()),
            [("Build", "abc1234"), ("Revision", "benchmark-00042")],
            "one row per label, the report's own first",
        );
    }

    #[test]
    fn a_reporters_fact_is_masked_like_any_other() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let reporter = reporter.with_fact("Deployed by", "ada@example.com");

        reporter.report(Report::new(Source::Server, "panic", "boom"));

        let report = inbox.receiver.try_recv().expect("the report is queued");
        assert_eq!(
            labelled(report.facts()),
            [("Deployed by", "[redacted email]")]
        );
    }

    #[test]
    fn a_report_already_recorded_keeps_its_fingerprint_through_redaction() {
        // A report's signature is redacted before it is hashed, so a redaction
        // rule that masks something ordinary moves every fault it appears in,
        // and each moved fault is filed again. The values are written out
        // rather than computed, from signatures holding what a rule could
        // mistake for a secret (escapes that decode to nothing secret, a
        // percent sign, backslashes, OAuth error words, names ending in a
        // secret's name) and from secrets already masked, whose masked form
        // must not change either. A failure means the change has to stop
        // moving them.
        let pinned = [
            (
                Source::Server,
                "GET /operator/entries/{entry_id}",
                "882604166179fd46",
            ),
            (
                Source::Server,
                "GET /search?q=caf%C3%A9&page=2 answered 500",
                "8a6f433aaee9d890",
            ),
            (
                Source::Server,
                "disk 95% full while writing %s",
                "73c3c1071a2414a8",
            ),
            (
                Source::Worker,
                r#"invalid JSON: {"name":"Ada\u0020L","note":"a\/b"} at line 1"#,
                "6298a3bee0cd728e",
            ),
            (
                Source::Worker,
                r"failed to open C:\uploads\x41\report.json",
                "d873f407a263e296",
            ),
            (
                Source::Server,
                "device poll answered expired_token: the code expired",
                "68b47ec8127c6139",
            ),
            (
                Source::Server,
                "column \"user_session_id\" = $1 refused: invalid_token: unknown",
                "569970bd624a73ed",
            ),
            (
                Source::Browser,
                "TypeError: x is undefined\nat Row (src/pages/Settings.tsx:42:7)",
                "8e41e46bee3f4a8b",
            ),
            (
                Source::Server,
                "stripe answered 400 for /v1/customers/cus_Nffr2X%20 (signature: none)",
                "025f77fa40316b05",
            ),
            (
                Source::Server,
                "vendor refused Bearer abc123def456ghi789 with 401",
                "2dce864016a25358",
            ),
            (
                Source::Server,
                "could not connect to postgres://app:hunter2@db.internal:5432/app",
                "b99d1e9fcc3e491b",
            ),
            (
                Source::Server,
                "no account for ada@example.com; token=abc123 rejected",
                "84990a0ab0854f94",
            ),
            (
                Source::Server,
                "smtp: 535 5.7.8 Authentication credentials invalid",
                "57df01a0f7c4d7f6",
            ),
        ];

        for (source, signature, recorded) in pinned {
            let report = Report::new(source, "http.request.failed", "boom").signature(signature);
            assert_eq!(report.fingerprint(), recorded, "{signature}");
        }
    }
}
