//! What a browser sends when something failed in it, and the report it becomes.
//!
//! `@jalapenolabs/anubis`'s error reporter posts one [`BrowserReport`] per
//! fault to `POST /reporting/errors`: an uncaught error, a rejected promise
//! nobody handled, a render an error boundary caught, a `5xx` that only a
//! gateway answered, or requests that never got an answer at all. Everything
//! in it was written by a browser, which may be anybody's, so it is bounded
//! before it is read and every text passes through [`super::Report`]'s
//! redaction.
//!
//! # What is left out
//!
//! The reporter leaves these out in the browser, and [`BrowserReport::dropped`]
//! leaves them out again here, before a stack is mapped or anything is
//! counted. The endpoint is public, and a tab still running last month's
//! bundle sends whatever that bundle says, so the browser's copy only saves
//! the request. `tests/fixtures/reporting/verdicts.json` holds the cases both
//! copies are tested against.
//!
//! | A report | Why it is no fault of the application's |
//! |---|---|
//! | `Script error.` with no stack, or a `ResizeObserver loop` notice | The browser talking |
//! | Frames from a browser extension (any `*-extension://` scheme) and none of the application's | Code something else put in the page. One beside the application's frames is still filed, as injected code can break the application's |
//! | Frames at the page's own path and none of the application's, where [`Deployment::inline_script_forbidden`] | The same: script injected inline, by an autoclicker, an automation tool, or the browser |
//! | A rejection that is exactly `CefSharp`'s `Object Not Found Matching Id:<n>, MethodName:<name>, ParamCount:<n>`, with no stack | An embedded browser (an email scanner opening a link) rejecting a call to an object its host tore down |
//! | A rejection that is ky's `HTTPError`, `NetworkError`, or `TimeoutError`, by ky's own words | A `4xx` is the caller's refusal surfacing where a page forgot to catch it; a `5xx` and a request with no answer are the request reports' to decide |
//! | A chunk that failed to load, from a build other than the deployed one | A tab or a crawler replaying an older bundle. Filed whenever either build is unknown |
//!
//! A report with no frames at all is filed: nothing places it outside the
//! application's code.
//!
//! # The fingerprint
//!
//! A thrown fault is the message plus the first [`SIGNIFICANT_FRAMES`] frames
//! of its stack, **after** [`super::SourceMaps`] maps them back to source and
//! writes them one way whichever browser sent them. Taken from the minified
//! stack instead, it would change with every build. A bundle's build hash
//! (`index-Dosbp4Bq.js`, base64 rather than hex, which normalizing would miss)
//! is masked wherever the signature still names one: in a frame no map could
//! place, and in a message such as a lazy chunk that failed to load.
//!
//! A failed request is its method and its route: the pattern the application
//! named (`/contests/:slug`), or else its path, normalized, so a route over
//! many ids is one fault. One request that got no answer is its method, route,
//! and whether it timed out or lost its connection; several failing together
//! are one `browser.connection.lost` fault whatever they were, because one
//! dropped connection fails every request in flight.
//!
//! **A URL's query is never part of a fault.** A message or a stack can name a
//! request's whole URL (ky's errors do) or a path with its query, so every `?`
//! or `#` part of one is dropped before anything else reads the report.
//!
//! # Its facts
//!
//! The page and a failed request's query, with every value masked but those
//! of [`Deployment::kept_query_parameters`] (the parameters the application
//! navigates with, which reproduce a fault). The bundle's `Build` beside the
//! `Server build`, because the two differing is itself the finding: a stale
//! tab. The browser (from the request's `User-Agent`, the one thing here the
//! page did not write), the account when the browser was signed in, under the
//! `Account` label every report naming an account uses, and never an address.
//! The report's own `Request id`, when it was `Received`, and when the
//! receiving instance started (`Instance started`): a lost connection received
//! seconds after its instance started is about a cold start. None of them is
//! part of the fingerprint.

use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Deserialize;
use uuid::Uuid;

use super::fingerprint::SIGNIFICANT_FRAMES;
use super::source_maps::SourceMaps;
use super::{Report, Source};

/// A bundle file's build hash: eight base64url characters before `.js`, `.mjs`,
/// or `.css`, as Vite and Rollup name chunks (`index-Dosbp4Bq.js`).
static BUNDLE_HASH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-[A-Za-z0-9_-]{8}(\.m?js|\.css)\b").expect("the bundle hash pattern is valid")
});

/// A URL's query or fragment, up to a frame's `:line:column` or the URL's end:
/// an absolute URL's, or a path's (`/api/invitations?claim=..`), which an
/// application's own message can name as easily.
static URL_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"((?:https?://[^\s?#'"()/]+)?/[^\s?#'"()]*)[?#][^\s'"()]*?((?::[0-9]+:[0-9]+)?(?:[\s'"()]|$))"#,
    )
    .expect("the URL query pattern is valid")
});

/// Where a frame ran: an optional scheme and host, a path, then
/// `:line:column`, in Chrome's `at fn (url:1:2)` and Firefox's `fn@url:1:2`
/// alike.
///
/// Looser than the source maps' pattern, which needs a script's file name: a
/// script injected inline is located at the page itself, `/` included.
static FRAME_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:(?P<scheme>[a-zA-Z][a-zA-Z0-9+.\-]*)://[^\s/()@]*)?(?P<path>/[^\s()@?#]*?)(?:[?#][^\s()@]*?)?:[0-9]+:[0-9]+",
    )
    .expect("the frame location pattern is valid")
});

/// A browser extension's scheme, in every browser: `chrome-extension`,
/// `moz-extension`, `safari-web-extension`, `ms-browser-extension`.
static EXTENSION_SCHEME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[a-z][a-z0-9+.\-]*-extension$").expect("the extension pattern is valid")
});

/// A script or stylesheet chunk that failed to load, as each browser and
/// bundler words it.
static CHUNK_FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)failed to fetch dynamically imported module|error loading dynamically imported module|importing a module script failed|unable to preload css|chunkloaderror|loading (?:css )?chunk \S+ failed",
    )
    .expect("the chunk failure pattern is valid")
});

/// `CefSharp`'s rejection when a page calls an object its host tore down, named
/// `Error` or nothing. Anything else carrying these words is a fault.
static EMBEDDED_BRIDGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:Error: )?Object Not Found Matching Id:[0-9]+, MethodName:[A-Za-z_$][A-Za-z0-9_$]*, ParamCount:[0-9]+$",
    )
    .expect("the embedded browser pattern is valid")
});

/// How ky's errors begin, which is how a rejected one reads once sent: an
/// `HTTPError` (a `4xx` is the caller's refusal surfacing where a page forgot
/// to catch it, and a `5xx` the request report's to decide), and a
/// `NetworkError` or `TimeoutError` (the connection report's). Matched by
/// ky's own words, so a `TimeoutError` a plain `fetch` met is still a fault.
const KY_REJECTIONS: [&str; 3] = [
    "HTTPError: Request failed with ",
    "NetworkError: Request failed due to a network error: ",
    "TimeoutError: Request timed out: ",
];

/// What a query value outside the kept parameters reads as.
const MASKED: &str = "[redacted]";

/// Longest stack read, in characters, before anything else looks at it.
///
/// The issue quotes far less; this bounds the work a stranger can ask for, as
/// the route's body limit bounds the bytes.
const STACK_LIMIT: usize = 16_000;

/// Most unanswered requests a report is read for. The browser sends fewer.
const MAX_UNANSWERED: usize = 100;

/// How many unanswered requests a lost connection's report lists by route.
const LISTED_ROUTES: usize = 8;

/// The kind of several requests that got no answer together.
const LOST_CONNECTION: &str = "browser.connection.lost";

/// Which kind of failure a browser saw.
///
/// Closed, because it becomes half of every fingerprint as a `&'static str`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserFault {
    /// An error nothing caught (`window`'s `error` event).
    Error,
    /// A rejected promise nothing handled (`unhandledrejection`).
    Rejection,
    /// A render an error boundary caught.
    Render,
    /// An API call answered with a `5xx` only a gateway could have sent.
    Request,
    /// API calls that never got an answer: the connection dropped, or the
    /// client's wait ran out.
    Connection,
}

impl BrowserFault {
    /// The report's kind. Several unanswered requests together are
    /// `browser.connection.lost` instead of this.
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::Error => "browser.error",
            Self::Rejection => "browser.rejection",
            Self::Render => "browser.render",
            Self::Request => "browser.request",
            Self::Connection => "browser.connection",
        }
    }
}

/// The request a [`BrowserFault::Request`] is about.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FailedRequest {
    /// `GET`, `POST`, and so on.
    pub method: String,
    /// The path it was sent to, and its query with every value masked but the
    /// kept parameters'.
    pub path: String,
    /// The route pattern the application named for it, such as
    /// `/contests/:slug`, when it named one.
    #[serde(default)]
    pub route: Option<String>,
    /// What it was answered with: a `5xx` carrying no request id, so not the
    /// application's.
    pub status: u16,
}

/// Why a request got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoAnswer {
    /// The connection failed: ky's `NetworkError`.
    Network,
    /// The client's wait ran out: ky's `TimeoutError`.
    Timeout,
}

impl NoAnswer {
    fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Network => "lost its connection",
            Self::Timeout => "timed out",
        }
    }
}

/// One request a [`BrowserFault::Connection`] is about.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UnansweredRequest {
    /// `GET`, `POST`, and so on.
    pub method: String,
    /// As [`FailedRequest::path`].
    pub path: String,
    /// As [`FailedRequest::route`].
    #[serde(default)]
    pub route: Option<String>,
    /// Why it got no answer.
    pub why: NoAnswer,
}

/// One fault, as `@jalapenolabs/anubis` sends it.
///
/// Fields a newer package adds are ignored rather than refused, so a browser
/// running a newer bundle against an older server is still heard.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BrowserReport {
    /// What failed.
    pub kind: BrowserFault,
    /// The error's message, such as `TypeError: x is undefined`.
    #[serde(default)]
    pub message: String,
    /// The error's stack, as the browser wrote it.
    #[serde(default)]
    pub stack: Option<String>,
    /// For a render, React's component stack.
    #[serde(default)]
    pub component_stack: Option<String>,
    /// The page's path, and its query with every value masked but the kept
    /// parameters'.
    #[serde(default)]
    pub page: Option<String>,
    /// The build the bundle was stamped with.
    #[serde(default)]
    pub build: Option<String>,
    /// For a [`BrowserFault::Request`], which one.
    #[serde(default)]
    pub request: Option<FailedRequest>,
    /// For a [`BrowserFault::Connection`], every request that got no answer.
    #[serde(default)]
    pub unanswered: Vec<UnansweredRequest>,
}

/// Why a browser's report could not become a [`Report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidBrowserReport {
    /// A [`BrowserFault::Request`] that names no request, or a request that is
    /// not a `5xx`.
    NoFailedRequest,
    /// A [`BrowserFault::Connection`] that names no request.
    NoUnansweredRequest,
}

impl std::fmt::Display for InvalidBrowserReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoFailedRequest => {
                "A request report names the request, which was answered with a 5xx."
            }
            Self::NoUnansweredRequest => "A connection report names the requests that failed.",
        })
    }
}

impl std::error::Error for InvalidBrowserReport {}

/// Why a browser's report was left out; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dropped {
    BrowserNoise,
    Injected,
    EmbeddedBrowser,
    KyRejection,
    AnotherBuild,
}

impl Dropped {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::BrowserNoise => "browser noise",
            Self::Injected => "code injected into the page",
            Self::EmbeddedBrowser => "an embedded browser's bridge",
            Self::KyRejection => "a request failure the request reports decide on",
            Self::AnotherBuild => "a chunk from another build",
        }
    }
}

/// What the deployment knows that a browser's report is read against, built
/// once with the intake.
#[derive(Debug, Clone)]
pub(crate) struct Deployment {
    /// The frontend build's maps, and the build they describe.
    pub source_maps: SourceMaps,
    /// Whether the content security policy lets the page run script from files
    /// alone (no `'unsafe-inline'`, nonce, or hash), which makes a frame at the
    /// page's own path code something else put there.
    pub inline_script_forbidden: bool,
    /// The query parameters whose values a report keeps.
    pub kept_query_parameters: Arc<[String]>,
    /// The build this server runs, for the `Server build` fact.
    pub server_build: Option<String>,
    /// When this instance started.
    pub instance_started: DateTime<Utc>,
}

/// What the request a report arrived on says about it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Arrival<'a> {
    /// The request's `User-Agent`.
    pub browser: Option<&'a str>,
    /// The account its session resolved to.
    pub account: Option<Uuid>,
    /// The request's own id.
    pub request_id: Option<&'a str>,
    /// When it arrived.
    pub received: DateTime<Utc>,
}

impl Deployment {
    /// `target` (a path, its query, its fragment) with every query value
    /// masked but the kept parameters'; see [`masked`].
    pub(crate) fn mask(&self, target: &str) -> String {
        match masked(target, &self.kept_query_parameters) {
            (path, Some(query)) => format!("{path}?{query}"),
            (path, None) => path.to_owned(),
        }
    }
}

impl BrowserReport {
    /// Why this report is no fault of the application's, if it is not; see
    /// the module docs. Cheap, and asked before anything else is done.
    pub(crate) fn dropped(&self, deployment: &Deployment) -> Option<Dropped> {
        if matches!(self.kind, BrowserFault::Request | BrowserFault::Connection) {
            return None;
        }

        let message = self.message.trim();
        let stackless = self
            .stack
            .as_deref()
            .is_none_or(|stack| stack.trim().is_empty());

        if (stackless && message.trim_end_matches('.') == "Script error")
            || message.contains("ResizeObserver loop")
        {
            return Some(Dropped::BrowserNoise);
        }
        if self.kind == BrowserFault::Rejection {
            if KY_REJECTIONS
                .iter()
                .any(|rejection| message.starts_with(rejection))
            {
                return Some(Dropped::KyRejection);
            }
            if stackless && EMBEDDED_BRIDGE.is_match(message) {
                return Some(Dropped::EmbeddedBrowser);
            }
        }
        if self.ran_only_injected_code(deployment) {
            return Some(Dropped::Injected);
        }

        let sent = self.build.as_deref().map(str::trim);
        if let (Some(sent), Some(deployed)) = (sent, deployment.source_maps.build())
            && !sent.is_empty()
            && sent != deployed
            && CHUNK_FAILURE.is_match(message)
        {
            return Some(Dropped::AnotherBuild);
        }
        None
    }

    /// Whether at least one frame, in the stack or the component stack, is
    /// code injected into the page and none is the application's.
    fn ran_only_injected_code(&self, deployment: &Deployment) -> bool {
        let page = self
            .page
            .as_deref()
            .map(|page| page.split(['?', '#']).next().unwrap_or_default());

        let mut injected = 0_usize;
        let mut ours = 0_usize;
        for text in [self.stack.as_deref(), self.component_stack.as_deref()]
            .into_iter()
            .flatten()
        {
            for frame in bounded(text)
                .lines()
                .filter_map(|line| FRAME_URL.captures(line))
            {
                let extension = frame
                    .name("scheme")
                    .is_some_and(|scheme| EXTENSION_SCHEME.is_match(scheme.as_str()));
                let inline = deployment.inline_script_forbidden && page == Some(&frame["path"]);
                if extension || inline {
                    injected += 1;
                } else {
                    ours += 1;
                }
            }
        }
        injected > 0 && ours == 0
    }

    /// The report this becomes; see the module docs.
    ///
    /// # Errors
    /// [`InvalidBrowserReport`] for a request report that names no `5xx`, or a
    /// connection report that names no request.
    pub(crate) async fn into_report(
        self,
        deployment: &Deployment,
        arrival: &Arrival<'_>,
    ) -> Result<Report, InvalidBrowserReport> {
        let kept = &deployment.kept_query_parameters;
        let mut report = match self.kind {
            BrowserFault::Request => {
                let request = self
                    .request
                    .filter(|request| (500..=599).contains(&request.status))
                    .ok_or(InvalidBrowserReport::NoFailedRequest)?;
                let method = request.method.to_uppercase();
                let (path, query) = masked(&request.path, kept);
                let route = request
                    .route
                    .as_deref()
                    .map(str::trim)
                    .filter(|route| !route.is_empty());

                let report = Report::new(
                    Source::Browser,
                    self.kind.kind(),
                    format!("{method} {path} answered {}", request.status),
                )
                .signature(format!("{method} {}", route.unwrap_or(path)));
                with_request_facts(report, route, query.as_deref())
            }
            BrowserFault::Connection => unanswered(&self.unanswered, kept)?,
            BrowserFault::Error | BrowserFault::Rejection | BrowserFault::Render => {
                let message = without_queries(self.message.trim());
                let message = if message.is_empty() {
                    "An error with no message".to_owned()
                } else {
                    message
                };

                // One report's share of the mapping work, which its component
                // stack spends from too.
                let mut mapping = deployment.source_maps.mapping();
                let stack = mapping
                    .resolve(&without_queries(&bounded(
                        self.stack.as_deref().unwrap_or_default(),
                    )))
                    .await;
                let mut signature = without_bundle_hashes(&message);
                for frame in stack.frames.iter().take(SIGNIFICANT_FRAMES) {
                    signature.push('\n');
                    signature.push_str(&without_bundle_hashes(frame));
                }

                let mut detail = stack.text;
                if let Some(components) = &self.component_stack {
                    let components = mapping
                        .resolve(&without_queries(&bounded(components)))
                        .await;
                    detail.push_str("\n\nThe component stack:\n");
                    detail.push_str(components.text.trim_start_matches('\n'));
                }

                Report::new(Source::Browser, self.kind.kind(), &message)
                    .signature(signature)
                    .detail(detail)
            }
        };

        let page = self.page.as_deref().map(|page| deployment.mask(page));
        let received = arrival.received.format("%Y-%m-%d %H:%M:%S UTC").to_string();
        let started = deployment
            .instance_started
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string();
        let account = arrival.account.map(|account| account.to_string());
        for (label, value) in [
            ("Page", page.as_deref()),
            ("Build", self.build.as_deref()),
            ("Server build", deployment.server_build.as_deref()),
            ("Browser", arrival.browser),
            ("Account", account.as_deref()),
            ("Request id", arrival.request_id),
            ("Received", Some(received.as_str())),
            ("Instance started", Some(started.as_str())),
        ] {
            if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
                report = report.fact(label, value);
            }
        }
        Ok(report)
    }
}

/// The report for requests that got no answer: by its route when one failed
/// alone, and one fault whatever they were when several failed together.
fn unanswered(
    requests: &[UnansweredRequest],
    kept: &[String],
) -> Result<Report, InvalidBrowserReport> {
    let requests = &requests[..requests.len().min(MAX_UNANSWERED)];
    match requests {
        [] => Err(InvalidBrowserReport::NoUnansweredRequest),
        [request] => {
            let method = request.method.to_uppercase();
            let (path, query) = masked(&request.path, kept);
            let route = request
                .route
                .as_deref()
                .map(str::trim)
                .filter(|route| !route.is_empty());

            let report = Report::new(
                Source::Browser,
                BrowserFault::Connection.kind(),
                format!("{method} {path} {}", request.why.describe()),
            )
            .signature(format!(
                "{method} {} {}",
                route.unwrap_or(path),
                request.why.as_str()
            ));
            Ok(with_request_facts(report, route, query.as_deref()))
        }
        several => {
            let mut timed_out = 0_usize;
            let mut listed = Vec::with_capacity(LISTED_ROUTES + 1);
            for (index, request) in several.iter().enumerate() {
                if request.why == NoAnswer::Timeout {
                    timed_out += 1;
                }
                if index < LISTED_ROUTES {
                    let (path, _query) = masked(&request.path, kept);
                    let route = request
                        .route
                        .as_deref()
                        .map(str::trim)
                        .filter(|route| !route.is_empty())
                        .unwrap_or(path);
                    listed.push(format!(
                        "{} {route}: {}",
                        request.method.to_uppercase(),
                        request.why.describe()
                    ));
                }
            }
            if several.len() > LISTED_ROUTES {
                listed.push(format!("and {} more", several.len() - LISTED_ROUTES));
            }

            let summary = format!(
                "{} requests got no answer together: {timed_out} timed out, {} lost the \
                 connection",
                several.len(),
                several.len() - timed_out,
            );
            // Its kind alone: which requests happened to be in flight is no
            // part of what failed.
            Ok(Report::new(Source::Browser, LOST_CONNECTION, summary)
                .signature("")
                .detail(listed.join("\n")))
        }
    }
}

/// `report` with a failed request's route and masked query as facts.
fn with_request_facts(report: Report, route: Option<&str>, query: Option<&str>) -> Report {
    let report = match route {
        Some(route) => report.fact("Route", route),
        None => report,
    };
    match query {
        Some(query) => report.fact("Query", query),
        None => report,
    }
}

/// `target`'s path, and its query with every value but `kept`'s masked. Its
/// fragment is dropped.
///
/// - A kept parameter keeps its value as sent (a fact passes through
///   redaction like any other text), unless the value is itself a URL with a
///   query or a fragment: `next=/claim-invitation?token=..` keeps
///   `/claim-invitation` alone, because the query it nests is no parameter the
///   application navigates with.
/// - Every other value reads `[redacted]`, and so does a part with no `=` at
///   all, which can be a token passed as the whole query.
///
/// Names are compared decoded, so `tab` keeps `t%61b`'s value too.
/// `tests/fixtures/reporting/masking.json` holds the cases the browser's copy
/// runs as well.
fn masked<'a>(target: &'a str, kept: &[String]) -> (&'a str, Option<String>) {
    let target = target.split('#').next().unwrap_or_default();
    let Some((path, query)) = target.split_once('?') else {
        return (target, None);
    };

    let mut masked = String::with_capacity(query.len());
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        if !masked.is_empty() {
            masked.push('&');
        }

        let (name, value) = match pair.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (pair, None),
        };
        let decoded_name = url::form_urlencoded::parse(name.as_bytes())
            .next()
            .map(|(decoded, _value)| decoded.into_owned())
            .unwrap_or_default();
        if !kept.contains(&decoded_name) {
            if value.is_some() {
                masked.push_str(name);
                masked.push('=');
            }
            masked.push_str(MASKED);
            continue;
        }

        masked.push_str(name);
        let Some(value) = value else {
            continue;
        };
        masked.push('=');
        // Decoded as the value of an unnamed pair, since a nested URL's own
        // `=` is part of the value.
        let decoded_value = url::form_urlencoded::parse(format!("={value}").as_bytes())
            .next()
            .map(|(_name, decoded)| decoded.into_owned())
            .unwrap_or_default();
        match decoded_value.split_once(['?', '#']) {
            Some((nested_path, _nested)) => {
                masked.extend(url::form_urlencoded::byte_serialize(nested_path.as_bytes()));
            }
            None => masked.push_str(value),
        }
    }
    (path, (!masked.is_empty()).then_some(masked))
}

/// `value`, cut to [`STACK_LIMIT`] characters before anything reads it.
fn bounded(value: &str) -> String {
    value.chars().take(STACK_LIMIT).collect()
}

/// `text` with every URL's query and fragment dropped; see the module docs.
fn without_queries(text: &str) -> String {
    URL_QUERY.replace_all(text, "${1}${2}").into_owned()
}

/// `text` with every bundle file's build hash masked, for a signature.
fn without_bundle_hashes(text: &str) -> String {
    BUNDLE_HASH.replace_all(text, "-<hash>${1}").into_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};
    use serde::Deserialize;
    use uuid::Uuid;

    use super::{
        Arrival, BrowserFault, BrowserReport, Deployment, Dropped, FailedRequest,
        InvalidBrowserReport, NoAnswer, UnansweredRequest, masked,
    };
    use crate::reporting::SourceMaps;

    fn deployment() -> Deployment {
        Deployment {
            source_maps: SourceMaps::none(),
            inline_script_forbidden: false,
            kept_query_parameters: Arc::from(["tab".to_owned()]),
            server_build: Some("1.5.0".to_owned()),
            instance_started: Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap(),
        }
    }

    fn arrival() -> Arrival<'static> {
        Arrival {
            browser: Some("Firefox"),
            account: None,
            request_id: Some("6b1f0c9e-request"),
            received: Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 4).unwrap(),
        }
    }

    fn thrown(message: &str, stack: &str) -> BrowserReport {
        BrowserReport {
            kind: BrowserFault::Error,
            message: message.to_owned(),
            stack: Some(stack.to_owned()),
            component_stack: None,
            page: Some("/teams/7f0c2b9e-0000-4000-8000-000000000000/settings".to_owned()),
            build: Some("1.4.0".to_owned()),
            request: None,
            unanswered: Vec::new(),
        }
    }

    fn request(path: &str, route: Option<&str>, status: u16) -> BrowserReport {
        BrowserReport {
            kind: BrowserFault::Request,
            message: String::new(),
            stack: None,
            component_stack: None,
            page: None,
            build: None,
            request: Some(FailedRequest {
                method: "get".to_owned(),
                path: path.to_owned(),
                route: route.map(str::to_owned),
                status,
            }),
            unanswered: Vec::new(),
        }
    }

    fn unanswered(requests: &[(&str, &str, NoAnswer)]) -> BrowserReport {
        BrowserReport {
            kind: BrowserFault::Connection,
            message: String::new(),
            stack: None,
            component_stack: None,
            page: Some("/dashboard".to_owned()),
            build: None,
            request: None,
            unanswered: requests
                .iter()
                .map(|(method, path, why)| UnansweredRequest {
                    method: (*method).to_owned(),
                    path: (*path).to_owned(),
                    route: None,
                    why: *why,
                })
                .collect(),
        }
    }

    fn fact<'a>(report: &'a crate::reporting::Report, label: &str) -> Option<&'a str> {
        report
            .facts()
            .iter()
            .find(|fact| fact.label == label)
            .map(|fact| fact.value.as_str())
    }

    #[derive(Deserialize)]
    struct Verdicts {
        deployment: VerdictDeployment,
        cases: Vec<Verdict>,
    }

    #[derive(Deserialize)]
    struct VerdictDeployment {
        inline_script_forbidden: bool,
        deployed_build: String,
    }

    #[derive(Deserialize)]
    struct Verdict {
        name: String,
        filed: bool,
        report: BrowserReport,
    }

    #[test]
    fn every_shared_verdict_holds_on_the_server() {
        let verdicts: Verdicts =
            serde_json::from_str(include_str!("../../tests/fixtures/reporting/verdicts.json"))
                .expect("the verdicts parse");
        let deployment = Deployment {
            source_maps: SourceMaps::of_build(&verdicts.deployment.deployed_build),
            inline_script_forbidden: verdicts.deployment.inline_script_forbidden,
            ..deployment()
        };

        for verdict in &verdicts.cases {
            let dropped = verdict.report.dropped(&deployment);
            assert_eq!(
                dropped.is_none(),
                verdict.filed,
                "{}: {dropped:?}",
                verdict.name
            );
        }
    }

    #[derive(Deserialize)]
    struct Masking {
        kept: Vec<String>,
        cases: Vec<MaskingCase>,
    }

    #[derive(Deserialize)]
    struct MaskingCase {
        name: String,
        target: String,
        masked: String,
    }

    #[test]
    fn every_shared_masking_case_holds_on_the_server() {
        let masking: Masking =
            serde_json::from_str(include_str!("../../tests/fixtures/reporting/masking.json"))
                .expect("the masking cases parse");

        for case in &masking.cases {
            let joined = match masked(&case.target, &masking.kept) {
                (path, Some(query)) => format!("{path}?{query}"),
                (path, None) => path.to_owned(),
            };
            assert_eq!(joined, case.masked, "{}", case.name);
        }
    }

    #[test]
    fn an_inline_frame_is_the_pages_own_unless_the_deployment_forbids_inline_script() {
        let report = thrown(
            "Error: boom",
            "Error: boom\n    at https://app.example.com/settings:12:5",
        );
        let report = BrowserReport {
            page: Some("/settings".to_owned()),
            ..report
        };

        assert_eq!(report.dropped(&deployment()), None);
        let forbidding = Deployment {
            inline_script_forbidden: true,
            ..deployment()
        };
        assert_eq!(report.dropped(&forbidding), Some(Dropped::Injected));
    }

    #[tokio::test]
    async fn one_fault_from_two_builds_is_one_fingerprint_though_its_frames_are_unmapped() {
        let monday = thrown(
            "TypeError: x is undefined",
            "TypeError: x is undefined\n    at Xe (https://app.example.com/assets/index-Dosbp4Bq.js:1:4821)",
        )
        .into_report(&deployment(), &arrival())
        .await
        .expect("a thrown error is a report");
        let signed_in = Arrival {
            browser: Some("Chrome"),
            account: Some(Uuid::nil()),
            ..arrival()
        };
        let tuesday = thrown(
            "TypeError: x is undefined",
            "TypeError: x is undefined\n    at Qr (https://app.example.com/assets/index-BRsXc3lM.js:1:5310)",
        )
        .into_report(&deployment(), &signed_in)
        .await
        .expect("a thrown error is a report");

        assert_eq!(
            monday.fingerprint(),
            tuesday.fingerprint(),
            "neither the build, the browser, nor the account is part of a fingerprint"
        );
        assert_eq!(
            fact(&tuesday, "Account"),
            Some(Uuid::nil().to_string().as_str())
        );
        assert_eq!(monday.kind(), "browser.error");
        assert_eq!(fact(&monday, "Browser"), Some("Firefox"));
    }

    #[tokio::test]
    async fn a_report_names_both_builds_and_when_it_arrived() {
        let report = thrown("Error: boom", "")
            .into_report(&deployment(), &arrival())
            .await
            .expect("a thrown error is a report");

        assert_eq!(fact(&report, "Build"), Some("1.4.0"), "the bundle's");
        assert_eq!(fact(&report, "Server build"), Some("1.5.0"));
        assert_eq!(fact(&report, "Request id"), Some("6b1f0c9e-request"));
        assert_eq!(fact(&report, "Received"), Some("2026-12-07 09:00:04 UTC"));
        assert_eq!(
            fact(&report, "Instance started"),
            Some("2026-12-07 09:00:00 UTC")
        );
    }

    #[tokio::test]
    async fn a_page_keeps_the_values_it_navigates_with_and_masks_the_rest() {
        let report = BrowserReport {
            page: Some("/settings?tab=security&reset_token=abc&t%61b=x&flag#frag".to_owned()),
            ..thrown("Error: boom", "")
        }
        .into_report(&deployment(), &arrival())
        .await
        .expect("a thrown error is a report");

        assert_eq!(
            fact(&report, "Page"),
            Some("/settings?tab=security&reset_token=[redacted]&t%61b=x&[redacted]")
        );
    }

    #[tokio::test]
    async fn a_chunk_that_failed_to_load_is_one_fault_across_deploys() {
        let fingerprint = async |chunk: &str| {
            let message = format!(
                "TypeError: Failed to fetch dynamically imported module: \
                 https://app.example.com/assets/{chunk}"
            );
            thrown(&message, "")
                .into_report(&deployment(), &arrival())
                .await
                .expect("a thrown error is a report")
                .fingerprint()
        };

        assert_eq!(
            fingerprint("Settings-BxR3kL9q.js").await,
            fingerprint("Settings-C_9-aZ0p.js").await,
            "a bundle hash in the message changes with every build"
        );
        assert_ne!(
            fingerprint("Settings-BxR3kL9q.js").await,
            fingerprint("Billing-BxR3kL9q.js").await,
            "the chunk's own name still tells two faults apart"
        );
    }

    #[tokio::test]
    async fn a_failed_request_is_its_route_and_never_its_query() {
        let report = request("/account/teams/42/things?token=abc&tab=all", None, 502)
            .into_report(&deployment(), &arrival())
            .await
            .expect("a 502 is a report");

        assert_eq!(
            report.summary(),
            "GET /account/teams/42/things answered 502"
        );
        assert!(!report.summary().contains("token"));
        assert_eq!(fact(&report, "Query"), Some("token=[redacted]&tab=all"));
    }

    #[tokio::test]
    async fn a_route_the_application_named_makes_every_slug_one_fault() {
        let fingerprint = async |slug: &str| {
            request(&format!("/contests/{slug}"), Some("/contests/:slug"), 504)
                .into_report(&deployment(), &arrival())
                .await
                .expect("a 504 is a report")
                .fingerprint()
        };
        let unnamed = request("/contests/spring-open", None, 504)
            .into_report(&deployment(), &arrival())
            .await
            .expect("a 504 is a report");

        assert_eq!(
            fingerprint("spring-open").await,
            fingerprint("winter-cup").await
        );
        assert_ne!(unnamed.fingerprint(), fingerprint("spring-open").await);
    }

    #[tokio::test]
    async fn a_request_report_must_name_a_5xx() {
        let nameless = BrowserReport {
            request: None,
            ..request("/x", None, 502)
        };
        for refused in [nameless, request("/x", None, 404)] {
            let refused = refused.into_report(&deployment(), &arrival()).await;
            assert_eq!(refused.err(), Some(InvalidBrowserReport::NoFailedRequest));
        }
    }

    #[tokio::test]
    async fn one_request_without_an_answer_is_filed_by_its_route() {
        let timed_out = unanswered(&[("get", "/account/teams/42?tab=all", NoAnswer::Timeout)])
            .into_report(&deployment(), &arrival())
            .await
            .expect("a timeout is a report");
        let lost = unanswered(&[("get", "/account/teams/43", NoAnswer::Network)])
            .into_report(&deployment(), &arrival())
            .await
            .expect("a lost connection is a report");

        assert_eq!(timed_out.kind(), "browser.connection");
        assert_eq!(timed_out.summary(), "GET /account/teams/42 timed out");
        assert_eq!(lost.summary(), "GET /account/teams/43 lost its connection");
        assert_ne!(
            timed_out.fingerprint(),
            lost.fingerprint(),
            "a slow route and a dropped one are two faults"
        );
        assert_eq!(fact(&timed_out, "Query"), Some("tab=all"));
    }

    #[tokio::test]
    async fn requests_failing_together_are_one_lost_connection_whatever_they_were() {
        let paths: Vec<String> = (0..10).map(|index| format!("/things/{index}a")).collect();
        let burst: Vec<(&str, &str, NoAnswer)> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let why = if index < 3 {
                    NoAnswer::Timeout
                } else {
                    NoAnswer::Network
                };
                ("get", path.as_str(), why)
            })
            .collect();
        let lost = unanswered(&burst)
            .into_report(&deployment(), &arrival())
            .await
            .expect("a burst is a report");
        let other = unanswered(&[
            ("post", "/elsewhere", NoAnswer::Network),
            ("get", "/other", NoAnswer::Network),
        ])
        .into_report(&deployment(), &arrival())
        .await
        .expect("a burst is a report");

        assert_eq!(lost.kind(), "browser.connection.lost");
        assert_eq!(
            lost.summary(),
            "10 requests got no answer together: 3 timed out, 7 lost the connection"
        );
        assert_eq!(lost.fingerprint(), other.fingerprint(), "its kind alone");
        assert!(lost.detail_text().contains("GET /things/0a: timed out"));
        assert!(
            lost.detail_text().contains("and 2 more"),
            "{}",
            lost.detail_text()
        );
        assert!(!lost.detail_text().contains("/things/9a"));
    }

    #[tokio::test]
    async fn a_connection_report_must_name_a_request() {
        let refused = unanswered(&[]).into_report(&deployment(), &arrival()).await;

        assert_eq!(
            refused.err(),
            Some(InvalidBrowserReport::NoUnansweredRequest)
        );
    }

    #[tokio::test]
    async fn a_query_in_a_message_or_a_stack_never_travels() {
        let report = BrowserReport {
            kind: BrowserFault::Rejection,
            message: "TypeError: Request failed: GET \
                      https://app.example.com/oauth/callback?code=abc&state=xyz"
                .to_owned(),
            stack: Some(
                "TypeError: GET https://app.example.com/oauth/callback?code=abc\n    at \
                 https://app.example.com/assets/index-Dosbp4Bq.js?v=3#x:4:34"
                    .to_owned(),
            ),
            ..thrown("", "")
        }
        .into_report(&deployment(), &arrival())
        .await
        .expect("a rejection is a report");

        assert_eq!(
            report.summary(),
            "TypeError: Request failed: GET https://app.example.com/oauth/callback"
        );
        assert!(
            !report.detail_text().contains("code=abc"),
            "{}",
            report.detail_text()
        );
        assert!(
            report
                .detail_text()
                .contains("https://app.example.com/assets/index-Dosbp4Bq.js:4:34"),
            "a frame keeps its line and column: {}",
            report.detail_text()
        );
    }

    #[tokio::test]
    async fn a_path_an_application_names_loses_its_query_too() {
        let report = thrown("Error: GET /api/invitations/lookup?claim=abc failed", "")
            .into_report(&deployment(), &arrival())
            .await
            .expect("a thrown error is a report");

        assert_eq!(
            report.summary(),
            "Error: GET /api/invitations/lookup failed"
        );
    }

    #[tokio::test]
    async fn a_nul_a_browser_sent_cannot_fail_the_insert() {
        let report = thrown("SyntaxError: Unexpected token \u{0} in JSON", "")
            .into_report(&deployment(), &arrival())
            .await
            .expect("a thrown error is a report");

        assert!(!report.summary().contains('\0'), "{:?}", report.summary());
        assert!(report.summary().contains('\u{FFFD}'));
    }

    #[test]
    fn unknown_fields_are_ignored_so_a_newer_bundle_is_still_heard() {
        let report: BrowserReport = serde_json::from_value(serde_json::json!({
            "kind": "rejection",
            "message": "boom",
            "breadcrumbs": ["a newer package's field"],
        }))
        .expect("an unknown field is not a refusal");

        assert_eq!(report.kind, BrowserFault::Rejection);
    }
}
