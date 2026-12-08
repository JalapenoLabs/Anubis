//! Noticing failures without every call site having to report them.
//!
//! Three nets, each catching what the others cannot:
//!
//! | Net | Catches |
//! |---|---|
//! | [`ErrorLayer`] | Every `ERROR` event. The framework's convention is to log the cause where a failure happens and answer a generic `500`, so this is where most causes are. |
//! | [`install_panic_hook`] | Every panic, in a handler, a job, or a spawned task, with its location and a backtrace. |
//! | [`instrument`] | A `500` that logged no cause, and a handler that panicked, which it answers with a `500` rather than a dropped connection. |
//!
//! A `500` whose cause was logged is reported once, by the log line, and not
//! again by [`instrument`]: the layer remembers which request ids logged an
//! error, and the middleware asks before reporting.
//!
//! # What a report says about its request
//!
//! The request span [`crate::server::harden`] opens is the one record of a
//! request that lives as long as the request does, so both nets that see a
//! request read it: the method, the matched route, the path, the masked
//! query, the request id, and two fields recorded on it later, the account a
//! session or a connected client's token resolved, and the source the
//! request's routes are reported under ([`report_as`]). The layer reads them
//! from the event's own scope; [`instrument`] reads the account and the source
//! from the span it runs in, because both are learned inside the handler,
//! after it handed the request on. A panic is reported by a process-wide hook
//! that knows its thread and not its request, so it carries neither.

use std::any::Any;
use std::backtrace::Backtrace;
use std::fmt::{Debug, Write as _};

use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tower_http::catch_panic::CatchPanicLayer;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Span, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use super::{
    FileErrorReport, FileUserReport, Report, Reporter, SOURCE_FIELD, Source, redact_query,
};
use crate::http::ApiError;
use crate::jobs::Job;
use crate::server::{ENDUSER_ID_FIELD, RequestId};

/// The target every line this module and its siblings log under.
///
/// Ignored by [`ErrorLayer`], because a line about reporting that became a
/// report would be the loop the module docs describe.
const OWN_TARGET: &str = "anubis::reporting";

/// The field the job worker names a job's kind in.
const JOB_KIND_FIELD: &str = "job.kind";

/// What a report says about the request it happened in.
///
/// Read from the request span (see the module docs), or for an unexplained
/// `500` partly from the request itself. Anything else a span carries is the
/// application's business and stays in the logs.
#[derive(Debug, Default)]
struct RequestFacts {
    method: Option<String>,
    route: Option<String>,
    path: Option<String>,
    query: Option<String>,
    request_id: Option<String>,
    account: Option<String>,
    /// Where the request's routes asked for their faults to be filed, which
    /// is not a fact in the table but the report's source.
    source: Option<Source>,
}

impl RequestFacts {
    /// Reads the request from `spans`, outermost first.
    ///
    /// The outermost span naming a field wins, which is the request span: a
    /// span inside it naming the same field is about something narrower.
    fn from_spans<'a, R>(spans: impl Iterator<Item = SpanRef<'a, R>>) -> Self
    where
        R: LookupSpan<'a> + 'a,
    {
        let mut request = Self::default();
        for span in spans {
            let extensions = span.extensions();
            let Some(fields) = extensions.get::<Fields>() else {
                continue;
            };

            let slots = [
                (&mut request.method, "http.request.method"),
                (&mut request.route, "http.route"),
                (&mut request.path, "url.path"),
                (&mut request.query, "url.query"),
                (&mut request.request_id, "request.id"),
                (&mut request.account, ENDUSER_ID_FIELD),
            ];
            for (slot, field) in slots {
                if slot.is_none() {
                    *slot = fields.get(field).map(str::to_owned);
                }
            }
            if request.source.is_none() {
                request.source = fields.get(SOURCE_FIELD).and_then(Source::parse);
            }
        }
        request
    }

    /// Reads the request the current span belongs to.
    ///
    /// For code that runs inside the request but outside an event, as
    /// [`instrument`] does. Empty when the subscriber does not keep spans in a
    /// [`Registry`] or [`ErrorLayer`] is not installed, which is what stores
    /// the fields read here.
    fn current() -> Self {
        let read = Span::current()
            .with_subscriber(|(id, dispatch)| {
                let registry = dispatch.downcast_ref::<Registry>()?;
                let span = registry.span(id)?;
                Some(Self::from_spans(span.scope().from_root()))
            })
            .flatten();

        read.unwrap_or_else(|| {
            tracing::debug!(
                "the request span could not be read, so this report names no account and \
                 keeps the process's source",
            );
            Self::default()
        })
    }

    /// Adds each fact it holds to `report`, in the order an issue reads them.
    fn add_to(&self, mut report: Report) -> Report {
        let facts = [
            ("Method", &self.method),
            ("Route", &self.route),
            ("Path", &self.path),
            ("Query", &self.query),
            ("Request id", &self.request_id),
            ("Account", &self.account),
        ];
        for (label, value) in facts {
            if let Some(value) = value {
                report = report.fact(label, value);
            }
        }
        report
    }
}

/// Reports every `ERROR` event, with the request it happened in.
///
/// Add it to the subscriber beside the formatter; see
/// [`crate::telemetry::init_with_reporting`]. An event's **message template**
/// is the stable part of it, and the framework writes templates with escaped
/// placeholders (`"failed: {{error.message}}"`), so the template, plus the
/// event's `error.message` field normalized, is the signature: one call site
/// failing for one reason is one fault, however many rows it was about.
#[derive(Debug, Clone)]
pub struct ErrorLayer {
    reporter: Reporter,
}

impl ErrorLayer {
    /// A layer reporting through `reporter`.
    #[must_use]
    pub fn new(reporter: Reporter) -> Self {
        Self { reporter }
    }
}

/// An event's or a span's fields, as text.
#[derive(Debug, Default)]
struct Fields(Vec<(&'static str, String)>);

impl Fields {
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(field, _value)| *field == name)
            .map(|(_field, value)| value.as_str())
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name(), value.to_owned()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.push((field.name(), format!("{value:?}")));
    }
}

#[expect(
    clippy::renamed_function_params,
    reason = "the trait abbreviates its parameter names, and this codebase spells names out"
)]
impl<S> tracing_subscriber::Layer<S> for ErrorLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        if let Some(span) = context.span(id) {
            span.extensions_mut().insert(fields);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        if let Some(span) = context.span(id)
            && let Some(fields) = span.extensions_mut().get_mut::<Fields>()
        {
            values.record(fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let metadata = event.metadata();
        if *metadata.level() != Level::ERROR || metadata.target().starts_with(OWN_TARGET) {
            return;
        }

        let mut fields = Fields::default();
        event.record(&mut fields);
        // The job worker's own lines about a filing job that failed. Reported,
        // they would file issues about failing to file issues.
        if fields
            .get(JOB_KIND_FIELD)
            .is_some_and(|kind| kind == FileErrorReport::KIND || kind == FileUserReport::KIND)
        {
            return;
        }

        let template = fields.get("message").unwrap_or_default().to_owned();
        // `error.message` is the convention; a bare `%error` field is the
        // shorthand some call sites use for the same thing.
        let cause = fields
            .get("error.message")
            .or_else(|| fields.get("error"))
            .unwrap_or_default()
            .to_owned();

        let request = context
            .event_scope(event)
            .map(|scope| RequestFacts::from_spans(scope.from_root()))
            .unwrap_or_default();

        let mut report = Report::new(
            request.source.unwrap_or_else(|| self.reporter.source()),
            metadata.target(),
            render(&template, &fields),
        )
        .signature(format!("{template}\n{cause}"))
        .fact("Logged by", metadata.target());
        if let (Some(file), Some(line)) = (metadata.file(), metadata.line()) {
            report = report.fact("Location", format!("{file}:{line}"));
        }
        // The request before the event's own fields: an event may carry any
        // number of them, and when a report is full it is those that must give
        // way rather than who the fault happened to.
        report = request.add_to(report);
        for (name, value) in &fields.0 {
            if *name != "message" {
                report = report.fact(*name, value);
            }
        }

        if let Some(request_id) = &request.request_id {
            self.reporter.flag_request(request_id);
        }
        self.reporter.report(report);
    }
}

/// Fills a message template's `{field}` placeholders from the event's fields.
///
/// A placeholder naming no field is left as written, which is how a literal
/// brace in a message survives.
fn render(template: &str, fields: &Fields) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(open) = rest.find('{') {
        rendered.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            rendered.push_str(&rest[open..]);
            return rendered;
        };

        let name = &after[..close];
        match fields.get(name) {
            Some(value) => rendered.push_str(value),
            None => {
                let _ = write!(rendered, "{{{name}}}");
            }
        }
        rest = &after[close + 1..];
    }

    rendered.push_str(rest);
    rendered
}

/// Reports every panic in this process, then lets the previous hook run.
///
/// Process-wide, and meant to be installed once at boot. The report carries
/// where it panicked, what it said, and a backtrace captured whatever
/// `RUST_BACKTRACE` says, because a panic is rare enough to afford one and
/// useless without one. The previous hook still runs, so the panic still
/// reaches stderr the way it always did.
pub fn install_panic_hook(reporter: Reporter) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_message(info.payload());
        let location = info.location().map_or_else(
            || "an unknown location".to_owned(),
            |location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            },
        );
        let file = info.location().map_or("", |location| location.file());
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();

        reporter.report(
            Report::new(
                reporter.source(),
                "panic",
                format!("panicked at {location}: {message}"),
            )
            // The file and the message, not the line: a line moves with every
            // edit above it, and the digits would be masked anyway.
            .signature(format!("{file}\n{message}"))
            .fact("Location", &location)
            .fact("Thread", thread)
            .detail(Backtrace::force_capture().to_string()),
        );

        previous(info);
    }));
}

/// What a panic said, whatever it was given.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_owned();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "a panic with no message".to_owned()
}

/// Marks a `500` that answered a panic, which the panic hook already reported.
#[derive(Debug, Clone, Copy)]
struct Panicked;

/// Answers a panicking handler with a `500`, and reports `500`s nobody logged.
///
/// Apply it to the application's router, inside the framework's request-id
/// layer, which is where [`crate::server::serve`] puts every router:
///
/// ```ignore
/// let app = anubis::reporting::instrument(app, reporter.clone());
/// anubis::server::serve(app, pool, &config).await?;
/// ```
///
/// Without it a panic in a handler drops the connection, and the caller sees a
/// network error rather than the framework's error shape. A `500` whose cause
/// was logged at `ERROR` was reported by that line; one that was not, such as
/// `ApiError::internal()` returned from an unexpected state, is reported here,
/// under the route that answered it rather than the path, so a route over many
/// ids is one fault. It names the path, the masked query and the request id,
/// and the account and the [source](report_as) the request span learned while
/// the handler ran.
pub fn instrument(router: Router, reporter: Reporter) -> Router {
    router
        .layer(CatchPanicLayer::custom(answer_panic))
        .layer(axum::middleware::from_fn_with_state(
            reporter,
            report_unexplained,
        ))
}

/// Files what goes wrong in the requests `router` serves under `source`.
///
/// For routes that are a different half of the application from the process
/// serving them, so their faults are told apart at a glance: the framework's
/// MCP endpoints are reported under [`Source::Mcp`] this way, and an
/// application marks routes of its own that serve connected clients the same
/// way.
///
/// ```ignore
/// let downloads = anubis::reporting::report_as(downloads, Source::Mcp);
/// ```
///
/// It records the source on the request span [`crate::server::harden`]
/// opens, which every `ERROR` event in the request reads through
/// [`ErrorLayer`], including events in tasks the request spawned inside its
/// span, and so does [`instrument`] for an unexplained `500`. A request that
/// was not hardened has no span to record on, and its faults keep the
/// reporter's own source. A panic is never filed this way; see the module
/// docs.
///
/// **A fault moves to a new fingerprint when its source changes**, so routes
/// marked after faults were already counted under the server file those
/// faults once more, under the new source.
pub fn report_as(router: Router, source: Source) -> Router {
    router.layer(axum::middleware::from_fn(
        move |request: Request, next: Next| {
            Span::current().record(SOURCE_FIELD, source.as_str());
            next.run(request)
        },
    ))
}

/// The `500` a panicking handler answers with, in the framework's error shape.
fn answer_panic(_payload: Box<dyn Any + Send + 'static>) -> Response {
    let mut response = ApiError::internal().into_response();
    response.extensions_mut().insert(Panicked);
    response
}

/// Reports a `500` that neither a logged error nor a panic explained.
async fn report_unexplained(
    State(reporter): State<Reporter>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let route = request.extensions().get::<MatchedPath>().map_or_else(
        || request.uri().path().to_owned(),
        |matched| matched.as_str().to_owned(),
    );
    let mut facts = RequestFacts {
        method: Some(method.to_string()),
        route: Some(route.clone()),
        path: Some(request.uri().path().to_owned()),
        query: request.uri().query().map(redact_query),
        request_id: request
            .extensions()
            .get::<RequestId>()
            .map(|id| id.as_str().to_owned()),
        ..RequestFacts::default()
    };

    let response = next.run(request).await;

    // Forgotten whatever the status, so the memory only ever holds requests
    // still in flight.
    let logged = facts
        .request_id
        .as_deref()
        .is_some_and(|id| reporter.take_flag(id));
    let panicked = response.extensions().get::<Panicked>().is_some();

    if response.status() == StatusCode::INTERNAL_SERVER_ERROR && !logged && !panicked {
        // Learned inside the handler, after the request was handed on, so
        // only the request span still holds them.
        let learned = RequestFacts::current();
        facts.account = learned.account;

        reporter.report(
            facts.add_to(
                Report::new(
                    learned.source.unwrap_or_else(|| reporter.source()),
                    "http.request.failed",
                    format!("{method} {route} answered 500 without logging why"),
                )
                .signature(format!("{method} {route}")),
            ),
        );
    }

    response
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::routing::get;
    use diesel_async::AsyncPgConnection;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use tower::ServiceExt as _;
    use tracing::{Level, Span};
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::{ErrorLayer, Fields, instrument, panic_message, render, report_as};
    use crate::config::AppConfig;
    use crate::db::DbPool;
    use crate::jobs::Job;
    use crate::reporting::{FileErrorReport, FileUserReport, MAX_FACTS, Report, Reporter, Source};
    use crate::server::{ENDUSER_ID_FIELD, harden};

    #[test]
    fn an_error_event_is_reported_with_the_request_it_happened_in() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let subscriber = tracing_subscriber::registry().with(ErrorLayer::new(reporter.clone()));

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "http.request",
                http.request.method = "GET",
                url.path = "/operator/entries",
                request.id = "request-1",
            );
            let _entered = span.enter();

            // Not this module's own target, which the layer ignores.
            tracing::event!(
                target: "benchmark::grading::routes",
                Level::ERROR,
                error.message = "connection refused",
                "the entries could not be read: {{error.message}}",
            );
            tracing::error!(target: "anubis::reporting::filing", "a line about reporting");
            tracing::event!(
                target: "anubis::jobs::worker",
                Level::ERROR,
                job.kind = FileErrorReport::KIND,
                "a filing job died",
            );
            tracing::event!(
                target: "anubis::jobs::worker",
                Level::ERROR,
                job.kind = FileUserReport::KIND,
                "a user report's filing job died",
            );
            tracing::warn!(target: "benchmark::grading::routes", "only a warning");
        });

        let report = inbox
            .receiver
            .try_recv()
            .expect("the error must be reported");
        assert_eq!(report.kind(), "benchmark::grading::routes");
        assert_eq!(
            report.summary(),
            "the entries could not be read: connection refused"
        );
        let facts: Vec<(&str, &str)> = report
            .facts()
            .iter()
            .map(|fact| (fact.label.as_str(), fact.value.as_str()))
            .collect();
        assert!(facts.contains(&("Method", "GET")), "{facts:?}");
        assert!(facts.contains(&("Path", "/operator/entries")), "{facts:?}");
        assert!(facts.contains(&("Request id", "request-1")), "{facts:?}");

        assert!(
            inbox.receiver.try_recv().is_err(),
            "reporting's own lines, a filing job's death and a warning are not reports",
        );
        assert!(
            reporter.take_flag("request-1"),
            "the request is remembered as explained, so its 500 is not reported twice",
        );
        // Taken before anything here changed. What a request span carries is
        // added to a report's facts and never to what it is counted against,
        // so a fault logged in a request is the same fault it always was.
        assert_eq!(report.fingerprint(), "099c7460ce178280");
    }

    #[tokio::test]
    async fn a_500_nobody_logged_is_reported_under_its_route() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let router = Router::new().route(
            "/operator/entries/{entry_id}",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
        let app = instrument(router, reporter);

        let request = Request::builder()
            .uri("/operator/entries/42")
            .body(Body::empty())
            .expect("a well-formed request");
        let response = app.oneshot(request).await.expect("the router answers");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let report = inbox
            .receiver
            .try_recv()
            .expect("the unexplained 500 must be reported");
        assert_eq!(report.kind(), "http.request.failed");
        assert_eq!(
            report.summary(),
            "GET /operator/entries/{entry_id} answered 500 without logging why"
        );
        // Taken before anything here changed, and the same value the
        // fingerprint module pins for this route.
        assert_eq!(report.fingerprint(), "882604166179fd46");
    }

    /// A pool that never reaches a database. [`harden`] mounts a readiness
    /// probe over one, and nothing here asks it anything.
    fn unreachable_pool() -> DbPool {
        let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            "postgres://nobody:nobody@127.0.0.1:1/unreachable",
        );
        Pool::builder(manager)
            .build()
            .expect("a pool builds without connecting")
    }

    fn config() -> AppConfig {
        AppConfig::from_lookup(|_name| None).expect("the defaults parse")
    }

    /// The facts a report carries, as label and value, in order.
    fn facts(report: &Report) -> Vec<(&str, &str)> {
        report
            .facts()
            .iter()
            .map(|fact| (fact.label.as_str(), fact.value.as_str()))
            .collect()
    }

    /// Asks `app` for `uri`, answering the status.
    async fn status_of(app: &Router, uri: &str) -> StatusCode {
        let request = Request::builder()
            .uri(uri)
            .body(Body::empty())
            .expect("a well-formed request");
        app.clone()
            .oneshot(request)
            .await
            .expect("the router answers")
            .status()
    }

    /// Logs why it failed, as the framework's convention asks a handler to.
    async fn failing() -> StatusCode {
        tracing::event!(
            target: "benchmark::things",
            Level::ERROR,
            error.message = "connection refused",
            "the thing could not be read: {{error.message}}",
        );
        StatusCode::INTERNAL_SERVER_ERROR
    }

    /// The stack a request meets in production: hardened and instrumented,
    /// with routes of a connected client's beside the server's own.
    fn application(reporter: &Reporter) -> Router {
        let things = Router::new().route("/things/{thing_id}", get(failing));
        let connected = report_as(
            Router::new().route("/mcp", get(failing)).route(
                "/mcp/silent",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            ),
            Source::Mcp,
        );
        harden(
            instrument(things.merge(connected), reporter.clone()),
            unreachable_pool(),
            &config(),
        )
    }

    #[tokio::test]
    async fn a_fault_names_the_request_its_span_carries() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(ErrorLayer::new(reporter.clone())),
        );
        let app = application(&reporter);

        assert_eq!(
            status_of(&app, "/things/42?email=a%40b.com&token=x&code=y").await,
            StatusCode::INTERNAL_SERVER_ERROR
        );

        let report = inbox
            .receiver
            .try_recv()
            .expect("the logged failure must be reported");
        assert_eq!(report.source(), Source::Server);
        let facts = facts(&report);
        for expected in [
            ("Method", "GET"),
            ("Route", "/things/{thing_id}"),
            ("Path", "/things/42"),
            (
                "Query",
                "email=[redacted email]&token=[redacted]&code=[redacted]",
            ),
        ] {
            assert!(facts.contains(&expected), "{expected:?} in {facts:?}");
        }
        let request_id = facts
            .iter()
            .find(|(label, _value)| *label == "Request id")
            .map(|(_label, value)| *value);
        assert!(
            request_id.is_some_and(|id| id.parse::<uuid::Uuid>().is_ok()),
            "the id the server minted: {facts:?}",
        );
        assert!(
            inbox.receiver.try_recv().is_err(),
            "a 500 whose cause was logged is reported by the log line alone",
        );
    }

    #[tokio::test]
    async fn a_request_to_routes_reported_as_mcp_is_filed_under_mcp() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(ErrorLayer::new(reporter.clone())),
        );
        let app = application(&reporter);

        status_of(&app, "/mcp").await;
        let logged = inbox
            .receiver
            .try_recv()
            .expect("the logged failure must be reported");
        assert_eq!(logged.source(), Source::Mcp);
        assert_eq!(logged.kind(), "benchmark::things");

        // Nobody logged why, so the middleware reports it, and reads the
        // source from the span the handler ran in.
        status_of(&app, "/mcp/silent?page=2").await;
        let unexplained = inbox
            .receiver
            .try_recv()
            .expect("the unexplained 500 must be reported");
        assert_eq!(unexplained.source(), Source::Mcp);
        assert_eq!(unexplained.kind(), "http.request.failed");
        let facts = facts(&unexplained);
        assert!(facts.contains(&("Route", "/mcp/silent")), "{facts:?}");
        assert!(facts.contains(&("Query", "page=2")), "{facts:?}");

        // The server's own routes are not moved by a mark on someone else's.
        status_of(&app, "/things/7").await;
        let server = inbox
            .receiver
            .try_recv()
            .expect("the logged failure must be reported");
        assert_eq!(server.source(), Source::Server);
    }

    /// Records an account the way a resolved session does, then fails with
    /// more fields than an issue's table has rows.
    async fn crowded() -> StatusCode {
        Span::current().record(ENDUSER_ID_FIELD, "account-1");
        tracing::error!(
            target: "benchmark::crowded",
            f01 = 1, f02 = 2, f03 = 3, f04 = 4, f05 = 5, f06 = 6, f07 = 7, f08 = 8,
            f09 = 9, f10 = 10, f11 = 11, f12 = 12, f13 = 13, f14 = 14, f15 = 15, f16 = 16,
            "a failure with a great deal to say",
        );
        StatusCode::INTERNAL_SERVER_ERROR
    }

    #[tokio::test]
    async fn a_reporters_facts_and_the_request_survive_a_crowded_event() {
        let (reporter, mut inbox) = Reporter::new(Source::Server);
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(ErrorLayer::new(reporter.clone())),
        );
        // Stamped after capture was installed, as an application boots: it
        // reads its build once telemetry is already catching failures.
        let _reporter = reporter
            .with_fact("Build", "8fefac2")
            .with_fact("Revision", "benchmark-00042");
        let app = harden(
            Router::new().route("/crowded", get(crowded)),
            unreachable_pool(),
            &config(),
        );

        status_of(&app, "/crowded?page=2").await;
        let report = inbox
            .receiver
            .try_recv()
            .expect("the logged failure must be reported");
        let facts = facts(&report);

        assert_eq!(facts.len(), MAX_FACTS, "{facts:?}");
        assert_eq!(
            facts[MAX_FACTS - 2..],
            [("Build", "8fefac2"), ("Revision", "benchmark-00042")],
            "the reporter's facts close every report",
        );
        for expected in [
            ("Route", "/crowded"),
            ("Query", "page=2"),
            ("Account", "account-1"),
        ] {
            assert!(facts.contains(&expected), "{expected:?} in {facts:?}");
        }
        assert!(
            !facts.contains(&("f16", "16")),
            "the event's own fields are what give way: {facts:?}",
        );
    }

    fn fields(pairs: &[(&'static str, &str)]) -> Fields {
        Fields(
            pairs
                .iter()
                .map(|(name, value)| (*name, (*value).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn a_template_is_filled_from_the_events_fields() {
        let fields = fields(&[
            ("error.message", "connection refused"),
            ("rating.job", "42"),
        ]);

        assert_eq!(
            render(
                "the rating for {rating.job} failed: {error.message}",
                &fields
            ),
            "the rating for 42 failed: connection refused"
        );
    }

    #[test]
    fn a_placeholder_naming_no_field_is_left_as_written() {
        let fields = fields(&[]);

        assert_eq!(
            render("reading {id} from {", &fields),
            "reading {id} from {"
        );
    }

    #[test]
    fn a_panic_says_what_it_was_given() {
        assert_eq!(panic_message(&"boom"), "boom");
        assert_eq!(panic_message(&String::from("bang")), "bang");
        assert_eq!(panic_message(&42_u8), "a panic with no message");
    }
}
