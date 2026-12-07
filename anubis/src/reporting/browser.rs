//! What a browser sends when something failed in it, and the report it becomes.
//!
//! `@jalapenolabs/anubis`'s error reporter posts one [`BrowserReport`] per
//! fault to `POST /reporting/errors`: an uncaught error, a rejected promise
//! nobody handled, a render an error boundary caught, or an API call answered
//! with a `5xx` the application did not already report itself. Everything in
//! it was written by a browser, which may be anybody's, so it is bounded before
//! it is read and every text passes through [`super::Report`]'s redaction.
//!
//! # The fingerprint
//!
//! A thrown fault is the message plus the first [`super::fingerprint::SIGNIFICANT_FRAMES`]
//! frames of its stack, **after** [`super::SourceMaps`] maps them back to
//! source and writes them one way whichever browser sent them. Taken from the
//! minified stack instead, it would change with every build. A bundle's build
//! hash (`index-Dosbp4Bq.js`, base64 rather than hex, which normalizing would
//! miss) is masked wherever the signature still names one: in a frame no map
//! could place, and in a message such as a lazy chunk that failed to load. A
//! failed request is its method and path, normalized, so a route over many ids
//! is one fault and a family of `5xx` statuses is one issue.
//!
//! **A URL's query never travels.** A message or a stack can name a request's
//! whole URL (ky's `HTTPError` does), so every `?` or `#` part of one is
//! dropped before anything else reads the report, as the page is sent as its
//! path alone.
//!
//! # Its facts
//!
//! The page (its path alone), the application's version, the browser (from the
//! request's `User-Agent`, the one thing here the page did not write), and,
//! when the browser was signed in, the account's id under `Account`, the label
//! every report naming an account uses. Never an address. None of them is part
//! of the fingerprint.

use std::sync::LazyLock;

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

/// A URL's query or fragment, up to a frame's `:line:column` or the URL's end.
static URL_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(https?://[^\s?#'"()]+)[?#][^\s'"()]*?((?::\d+:\d+)?(?:[\s'"()]|$))"#)
        .expect("the URL query pattern is valid")
});

/// Longest stack read, in characters, before anything else looks at it.
///
/// The issue quotes far less; this bounds the work a stranger can ask for, as
/// the route's body limit bounds the bytes.
const STACK_LIMIT: usize = 16_000;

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
    /// An API call answered with a `5xx` the application did not report.
    Request,
}

impl BrowserFault {
    /// The report's kind.
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::Error => "browser.error",
            Self::Rejection => "browser.rejection",
            Self::Render => "browser.render",
            Self::Request => "browser.request",
        }
    }
}

/// The request a [`BrowserFault::Request`] is about.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FailedRequest {
    /// `GET`, `POST`, and so on.
    pub method: String,
    /// The path it was sent to, without its query.
    pub path: String,
    /// What it was answered with: a `5xx` the application did not answer,
    /// so it carries no request id.
    pub status: u16,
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
    pub message: String,
    /// The error's stack, as the browser wrote it.
    #[serde(default)]
    pub stack: Option<String>,
    /// For a render, React's component stack.
    #[serde(default)]
    pub component_stack: Option<String>,
    /// The page's path, without its query or fragment, which can carry tokens.
    #[serde(default)]
    pub page: Option<String>,
    /// The application's version, as the build stamped it.
    #[serde(default)]
    pub version: Option<String>,
    /// For a request, which one.
    #[serde(default)]
    pub request: Option<FailedRequest>,
}

/// Why a browser's report could not become a [`Report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidBrowserReport {
    /// A [`BrowserFault::Request`] that names no request, or a request that is
    /// not a `5xx`.
    NoFailedRequest,
}

impl std::fmt::Display for InvalidBrowserReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A request report names the request, which was answered with a 5xx.")
    }
}

impl std::error::Error for InvalidBrowserReport {}

impl BrowserReport {
    /// The report this becomes, its stack mapped through `maps`.
    ///
    /// `browser` is the user agent the request came with, and `account` the
    /// account its session resolved to, if any; see the module docs.
    ///
    /// # Errors
    /// [`InvalidBrowserReport`] for a request report that names no `5xx`.
    pub(crate) async fn into_report(
        self,
        maps: &SourceMaps,
        browser: Option<&str>,
        account: Option<Uuid>,
    ) -> Result<Report, InvalidBrowserReport> {
        let mut report = match self.kind {
            BrowserFault::Request => {
                let request = self
                    .request
                    .filter(|request| (500..=599).contains(&request.status))
                    .ok_or(InvalidBrowserReport::NoFailedRequest)?;
                let method = request.method.to_uppercase();
                let path = request.path.split(['?', '#']).next().unwrap_or_default();

                Report::new(
                    Source::Browser,
                    self.kind.kind(),
                    format!("{method} {path} answered {}", request.status),
                )
                .signature(format!("{method} {path}"))
            }
            BrowserFault::Error | BrowserFault::Rejection | BrowserFault::Render => {
                let message = without_queries(self.message.trim());
                let message = if message.is_empty() {
                    "An error with no message".to_owned()
                } else {
                    message
                };
                let stack = maps
                    .resolve(without_queries(&bounded(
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
                    let components = maps.resolve(without_queries(&bounded(components))).await;
                    detail.push_str("\n\nThe component stack:\n");
                    detail.push_str(components.text.trim_start_matches('\n'));
                }

                Report::new(Source::Browser, self.kind.kind(), &message)
                    .signature(signature)
                    .detail(detail)
            }
        };

        for (label, value) in [
            ("Page", self.page.as_deref()),
            ("Version", self.version.as_deref()),
            ("Browser", browser),
        ] {
            if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
                report = report.fact(label, value);
            }
        }
        if let Some(account) = account {
            report = report.fact("Account", account.to_string());
        }
        Ok(report)
    }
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
    use uuid::Uuid;

    use super::{BrowserFault, BrowserReport, FailedRequest, InvalidBrowserReport};
    use crate::reporting::SourceMaps;

    fn thrown(message: &str, stack: &str) -> BrowserReport {
        BrowserReport {
            kind: BrowserFault::Error,
            message: message.to_owned(),
            stack: Some(stack.to_owned()),
            component_stack: None,
            page: Some("/teams/7f0c2b9e-0000-4000-8000-000000000000/settings".to_owned()),
            version: Some("1.4.0".to_owned()),
            request: None,
        }
    }

    #[tokio::test]
    async fn one_fault_from_two_builds_is_one_fingerprint_though_its_frames_are_unmapped() {
        let maps = SourceMaps::none();
        let monday = thrown(
            "TypeError: x is undefined",
            "TypeError: x is undefined\n    at Xe (https://app.example.com/assets/index-Dosbp4Bq.js:1:4821)",
        )
        .into_report(&maps, Some("Firefox"), None)
        .await
        .expect("a thrown error is a report");
        let tuesday = thrown(
            "TypeError: x is undefined",
            "TypeError: x is undefined\n    at Qr (https://app.example.com/assets/index-BRsXc3lM.js:1:5310)",
        )
        .into_report(&maps, Some("Chrome"), Some(Uuid::nil()))
        .await
        .expect("a thrown error is a report");

        assert_eq!(
            monday.fingerprint(),
            tuesday.fingerprint(),
            "neither the build, the browser, nor the account is part of a fingerprint"
        );
        assert!(
            tuesday
                .facts()
                .iter()
                .any(|fact| fact.label == "Account" && fact.value == Uuid::nil().to_string())
        );
        assert_eq!(monday.kind(), "browser.error");
        assert!(
            monday
                .facts()
                .iter()
                .any(|fact| fact.label == "Browser" && fact.value == "Firefox")
        );
    }

    #[tokio::test]
    async fn a_chunk_that_failed_to_load_is_one_fault_across_deploys() {
        let maps = SourceMaps::none();
        let fingerprint = async |chunk: &str| {
            let message = format!(
                "TypeError: Failed to fetch dynamically imported module: \
                 https://app.example.com/assets/{chunk}"
            );
            thrown(&message, "")
                .into_report(&maps, None, None)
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
        let report = BrowserReport {
            kind: BrowserFault::Request,
            message: String::new(),
            stack: None,
            component_stack: None,
            page: None,
            version: None,
            request: Some(FailedRequest {
                method: "get".to_owned(),
                path: "/account/teams/42/things?token=abc".to_owned(),
                status: 502,
            }),
        }
        .into_report(&SourceMaps::none(), None, None)
        .await
        .expect("a 502 is a report");

        assert_eq!(
            report.summary(),
            "GET /account/teams/42/things answered 502"
        );
        assert!(!report.summary().contains("token"));
    }

    #[tokio::test]
    async fn a_request_report_must_name_a_5xx() {
        for request in [
            None,
            Some(FailedRequest {
                method: "GET".to_owned(),
                path: "/x".to_owned(),
                status: 404,
            }),
        ] {
            let refused = BrowserReport {
                kind: BrowserFault::Request,
                message: String::new(),
                stack: None,
                component_stack: None,
                page: None,
                version: None,
                request,
            }
            .into_report(&SourceMaps::none(), None, None)
            .await;

            assert_eq!(refused.err(), Some(InvalidBrowserReport::NoFailedRequest));
        }
    }

    #[tokio::test]
    async fn a_query_in_a_message_or_a_stack_never_travels() {
        let report = BrowserReport {
            kind: BrowserFault::Rejection,
            message: "HTTPError: Request failed with status code 404 Not Found: GET \
                      https://app.example.com/oauth/callback?code=abc&state=xyz"
                .to_owned(),
            stack: Some(
                "HTTPError: GET https://app.example.com/oauth/callback?code=abc\n    at \
                 https://app.example.com/assets/index-Dosbp4Bq.js?v=3#x:4:34"
                    .to_owned(),
            ),
            component_stack: None,
            page: None,
            version: None,
            request: None,
        }
        .into_report(&SourceMaps::none(), None, None)
        .await
        .expect("a rejection is a report");

        assert_eq!(
            report.summary(),
            "HTTPError: Request failed with status code 404 Not Found: GET \
             https://app.example.com/oauth/callback"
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
    async fn a_nul_a_browser_sent_cannot_fail_the_insert() {
        let report = thrown("SyntaxError: Unexpected token \u{0} in JSON", "")
            .into_report(&SourceMaps::none(), None, None)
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
