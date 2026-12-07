//! The routes browsers and people report through, mounted under `/reporting`.
//!
//! | Route | Router | Who | What |
//! |---|---|---|---|
//! | `POST /reporting/errors` | [`errors_router`] | Any browser, signed in or not | One fault a browser saw, recorded as a [`Source::Browser`] report |
//! | `POST /reporting/user-reports` | [`user_reports_router`] | Anyone; someone not signed in passes Cloudflare Turnstile | Feedback or a bug report, filed as an issue of its own |
//!
//! Two routers, so an application with a feedback system of its own mounts
//! the error intake alone and serves no second public form that files issues.
//!
//! Both are open to strangers, so both carry a budget per client, and each
//! bounds what it lets in on top of that:
//!
//! - **A fault nobody has seen** costs a row and maybe an issue, so a browser
//!   may introduce at most [`DEFAULT_NEW_FAULTS_PER_CLIENT`] an hour, and all
//!   browsers together at most [`DEFAULT_NEW_BROWSER_FAULTS`], both of which
//!   an application may change. The second is decided under an advisory lock,
//!   so reports arriving together cannot all pass one count. By default it is
//!   half the hourly issue ceiling every fault shares, so browsers inventing
//!   stacks leave a server fault its slots; an application raising it to the
//!   ceiling gives that up. A known fault is only ever counted.
//! - **A report that is no fault of the application's** (see
//!   [`super::browser`]) is left out before anything else is done with it.
//! - **A report from someone not signed in** is verified with Cloudflare
//!   Turnstile first, and refused whenever it cannot be.
//!
//! The error endpoint answers `202` whether a report was counted, filed, or
//! left out: a browser does nothing with the difference, and a stranger
//! probing which faults exist learns nothing from it.

use std::convert::Infallible;
use std::fmt::{self, Debug, Formatter};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::header::USER_AGENT;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Extension, Json, Router};
use chrono::{TimeDelta, Utc};
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::browser::{Arrival, BrowserReport, Deployment};
use super::source_maps::SourceMaps;
use super::turnstile::{Refusal, Turnstile};
use super::user_reports::{NewUserReport, UserReportKind, submit_user_report};
use super::{MAX_ISSUES_PER_WINDOW, Report, Source, new_since, record, seen};
use crate::auth::{CurrentUser, PASSWORD_CHANGE_REQUIRED, User};
use crate::credentials::Credentials;
use crate::db::DbPool;
use crate::http::ApiError;
use crate::rate_limit::{Budget, RateLimiter};
use crate::server::RequestId;

/// How many faults nobody has seen all browsers together may introduce in
/// [`NEW_FAULT_WINDOW`], unless the application says otherwise.
///
/// Half of [`super::MAX_ISSUES_PER_WINDOW`], because every new fault may
/// become an issue and the ceiling is shared with the server's own faults: a
/// burst of invented browser stacks must leave the server half its slots. A
/// genuine frontend breakage with more distinct faults than this is heard in
/// the next window, when the faults it repeats are new again.
pub const DEFAULT_NEW_BROWSER_FAULTS: u32 = 5;

/// How many faults nobody has seen one client may introduce in
/// [`NEW_FAULT_WINDOW`], unless the application says otherwise.
///
/// Under [`DEFAULT_NEW_BROWSER_FAULTS`], so one address never takes the whole
/// window: a broken release that shows one visitor more faults than this is
/// heard through the next visitor.
pub const DEFAULT_NEW_FAULTS_PER_CLIENT: u32 = 3;

/// The window both new-fault caps are counted over.
const NEW_FAULT_WINDOW: TimeDelta = TimeDelta::hours(1);

/// The advisory lock deciding whether a browser may introduce a new fault.
///
/// Taken before [`record`] takes the issue ceiling's, and only here, so the two
/// are always taken in one order. Arbitrary, and only has to differ from the
/// framework's other advisory locks (`...0001` to `...0003`).
const ADMISSION_LOCK: i64 = 0x414E_5542_4953_0004;

/// Largest fault report a browser may send.
///
/// A stack is the bulk of one and is read to 16,000 characters; the rest is a
/// few short fields. Anything larger is not a report.
const ERROR_BODY_LIMIT: usize = 64 * 1024;

/// Largest user report a browser may send: five thousand characters of
/// message, in the widest UTF-8, and its few short fields.
const USER_REPORT_BODY_LIMIT: usize = 32 * 1024;

/// The code a report from someone not signed in carries when it has no token.
pub const TURNSTILE_REQUIRED: &str = "turnstile_required";

/// The code a report carries when Cloudflare refused its token.
pub const TURNSTILE_FAILED: &str = "turnstile_failed";

/// The code a report carries when its token could not be verified right now.
pub const TURNSTILE_UNAVAILABLE: &str = "turnstile_unavailable";

/// The code a report from someone not signed in carries while no Turnstile
/// secret is stored, so only signed-in reports are accepted.
pub const TURNSTILE_UNCONFIGURED: &str = "turnstile_unconfigured";

/// What the reporting routes share. Cheap to clone.
#[derive(Clone)]
pub struct Intake {
    inner: Arc<Inner>,
}

struct Inner {
    pool: DbPool,
    credentials: Credentials,
    rate_limit: RateLimiter,
    deployment: Deployment,
    turnstile: Turnstile,
    new_browser_faults: u32,
    new_faults_per_client: u32,
    announce_without_message: bool,
}

impl Debug for Intake {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Intake")
            .field("deployment", &self.inner.deployment)
            .field("turnstile", &self.inner.turnstile)
            .field("new_browser_faults", &self.inner.new_browser_faults)
            .field("new_faults_per_client", &self.inner.new_faults_per_client)
            .finish_non_exhaustive()
    }
}

impl Intake {
    /// Starts building the routes' shared state.
    ///
    /// `credentials` holds the Turnstile secret, and `rate_limit` is the one
    /// limiter the application built for every router, so a client's budgets
    /// are one balance however it reaches them.
    #[must_use]
    pub fn builder(
        pool: DbPool,
        credentials: &Credentials,
        rate_limit: &RateLimiter,
    ) -> IntakeBuilder {
        IntakeBuilder {
            pool,
            credentials: credentials.clone(),
            rate_limit: rate_limit.clone(),
            source_maps: SourceMaps::none(),
            turnstile: Turnstile::new(),
            new_browser_faults: DEFAULT_NEW_BROWSER_FAULTS,
            new_faults_per_client: DEFAULT_NEW_FAULTS_PER_CLIENT,
            kept_query_parameters: Vec::new(),
            inline_script_forbidden: false,
            server_build: None,
            announce_without_message: false,
        }
    }
}

/// Builds an [`Intake`]; see [`Intake::builder`].
pub struct IntakeBuilder {
    pool: DbPool,
    credentials: Credentials,
    rate_limit: RateLimiter,
    source_maps: SourceMaps,
    turnstile: Turnstile,
    new_browser_faults: u32,
    new_faults_per_client: u32,
    kept_query_parameters: Vec<String>,
    inline_script_forbidden: bool,
    server_build: Option<String>,
    announce_without_message: bool,
}

impl Debug for IntakeBuilder {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntakeBuilder")
            .field("source_maps", &self.source_maps)
            .field("turnstile", &self.turnstile)
            .finish_non_exhaustive()
    }
}

impl IntakeBuilder {
    /// Maps browser stacks through the build's source maps before they are
    /// fingerprinted, and learns the deployed build from beside them. Without
    /// it, stacks are filed as the browser sent them.
    #[must_use]
    pub fn source_maps(mut self, source_maps: SourceMaps) -> Self {
        self.source_maps = source_maps;
        self
    }

    /// Verifies Turnstile tokens somewhere other than Cloudflare, such as a
    /// test's fake.
    #[must_use]
    pub fn turnstile(mut self, turnstile: Turnstile) -> Self {
        self.turnstile = turnstile;
        self
    }

    /// How many faults nobody has seen all browsers together may introduce an
    /// hour; [`DEFAULT_NEW_BROWSER_FAULTS`] otherwise. At the hourly issue
    /// ceiling or above, browsers can take every slot a server fault needs.
    #[must_use]
    pub fn new_browser_faults_per_hour(mut self, faults: u32) -> Self {
        self.new_browser_faults = faults;
        self
    }

    /// How many faults nobody has seen one client may introduce an hour;
    /// [`DEFAULT_NEW_FAULTS_PER_CLIENT`] otherwise.
    #[must_use]
    pub fn new_faults_per_client_per_hour(mut self, faults: u32) -> Self {
        self.new_faults_per_client = faults;
        self
    }

    /// The query parameters whose values a report keeps: the ones the
    /// application navigates with, such as a tab or a filter, which reproduce
    /// a fault. Every other value reads `[redacted]`. The browser masks the
    /// same before it sends; this is the copy a stale or foreign bundle
    /// cannot skip.
    #[must_use]
    pub fn kept_query_parameters<Name: Into<String>>(
        mut self,
        names: impl IntoIterator<Item = Name>,
    ) -> Self {
        self.kept_query_parameters = names.into_iter().map(Into::into).collect();
        self
    }

    /// Declares that the page runs script from files alone: the content
    /// security policy has no `'unsafe-inline'`, nonce, or hash in
    /// `script-src`, as the framework's own policy does when this process
    /// serves the single-page application. A frame at the page's own path is
    /// then script something else injected, and a report with only such
    /// frames is left out. Off unless declared, because a page that does run
    /// inline script would lose its real faults.
    #[must_use]
    pub fn inline_script_forbidden(mut self) -> Self {
        self.inline_script_forbidden = true;
        self
    }

    /// The build this server runs, which a browser's report names beside the
    /// bundle's as `Server build`: the two differing is a stale tab. Pass the
    /// same value the reporter's `Build` fact carries.
    #[must_use]
    pub fn server_build(mut self, build: impl Into<String>) -> Self {
        self.server_build = Some(build.into());
        self
    }

    /// Announces each person's report to the staff channels without its
    /// message: the kind, the page, and the account, and nothing the person
    /// wrote. For an application whose channels go to a third party that
    /// keeps what it is sent, or are read by agents.
    #[must_use]
    pub fn announce_user_reports_without_message(mut self) -> Self {
        self.announce_without_message = true;
        self
    }

    /// The routes' shared state.
    ///
    /// # Panics
    /// When a client may introduce more new faults an hour than every browser
    /// together, which is a mistake in the application's composition.
    #[must_use]
    pub fn build(self) -> Intake {
        assert!(
            self.new_faults_per_client <= self.new_browser_faults,
            "one client may introduce {} new faults an hour, more than every browser together \
             ({})",
            self.new_faults_per_client,
            self.new_browser_faults,
        );
        if i64::from(self.new_browser_faults) >= MAX_ISSUES_PER_WINDOW {
            tracing::warn!(
                reporting.new_browser_faults = self.new_browser_faults,
                reporting.ceiling = MAX_ISSUES_PER_WINDOW,
                "browsers may introduce {{reporting.new_browser_faults}} new faults an hour, so \
                 they can take all {{reporting.ceiling}} of the hour's issue slots",
            );
        }

        Intake {
            inner: Arc::new(Inner {
                pool: self.pool,
                credentials: self.credentials,
                rate_limit: self.rate_limit,
                deployment: Deployment {
                    source_maps: self.source_maps,
                    inline_script_forbidden: self.inline_script_forbidden,
                    kept_query_parameters: self.kept_query_parameters.into(),
                    server_build: self.server_build,
                    // Built at boot, so near enough when the instance started.
                    instance_started: Utc::now(),
                },
                turnstile: self.turnstile,
                new_browser_faults: self.new_browser_faults,
                new_faults_per_client: self.new_faults_per_client,
                announce_without_message: self.announce_without_message,
            }),
        }
    }
}

/// `POST /errors`, the browser's error intake, to mount under `/reporting`.
///
/// Carries the pool [`CurrentUser`] reads as an extension of its own, as the
/// auth router does, so a signed-in report is attributed to its account
/// wherever the router is mounted.
pub fn errors_router(intake: Intake) -> Router {
    let pool = intake.inner.pool.clone();
    Router::new()
        .route(
            "/errors",
            post(report_error).layer(intake.inner.rate_limit.layer(Budget::ErrorReports)),
        )
        .layer(DefaultBodyLimit::max(ERROR_BODY_LIMIT))
        .with_state(intake)
        .layer(Extension(pool))
}

/// `POST /user-reports`, the feedback and bug report form's, to mount under
/// `/reporting`. As [`errors_router`], it reads the session itself.
pub fn user_reports_router(intake: Intake) -> Router {
    let pool = intake.inner.pool.clone();
    Router::new()
        .route(
            "/user-reports",
            post(send_user_report).layer(intake.inner.rate_limit.layer(Budget::UserReports)),
        )
        .layer(DefaultBodyLimit::max(USER_REPORT_BODY_LIMIT))
        .with_state(intake)
        .layer(Extension(pool))
}

/// The address a request is charged to, read before the body is.
struct Client(Option<IpAddr>);

impl FromRequestParts<Intake> for Client {
    type Rejection = Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        state: &Intake,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let client = state
            .inner
            .rate_limit
            .client_address(&parts.headers, &parts.extensions);
        std::future::ready(Ok(Self(client)))
    }
}

/// `POST /reporting/errors`: one fault a browser saw.
async fn report_error(
    State(intake): State<Intake>,
    Client(client): Client,
    headers: HeaderMap,
    request_id: Option<Extension<RequestId>>,
    signed_in: Result<CurrentUser, ApiError>,
    Json(report): Json<BrowserReport>,
) -> Result<StatusCode, ApiError> {
    let deployment = &intake.inner.deployment;
    if let Some(dropped) = report.dropped(deployment) {
        tracing::debug!(
            report.reason = dropped.as_str(),
            "a browser's report was left out as {{report.reason}}",
        );
        return Ok(StatusCode::ACCEPTED);
    }

    let arrival = Arrival {
        browser: headers
            .get(USER_AGENT)
            .and_then(|value| value.to_str().ok()),
        // Whoever it happened to, when the browser was signed in. A session
        // that cannot be read costs the report its account, never the report.
        account: signed_in.ok().map(|CurrentUser(user)| user.id),
        request_id: request_id.as_ref().map(|Extension(id)| id.as_str()),
        received: Utc::now(),
    };
    let report = report
        .into_report(deployment, &arrival)
        .await
        .map_err(|invalid| ApiError::validation(invalid.to_string()))?;

    let mut connection = intake.inner.pool.get().await.map_err(|error| {
        tracing::warn!(
            error.message = %error,
            "a browser's error report could not reach the database: {{error.message}}",
        );
        ApiError::unavailable("The report could not be recorded right now.")
    })?;
    intake
        .record_browser_fault(&mut connection, &report, client)
        .await
        .map_err(|error| {
            tracing::warn!(
                error.message = %error,
                report.kind = report.kind(),
                "a browser's error report could not be recorded: {{error.message}}",
            );
            ApiError::unavailable("The report could not be recorded right now.")
        })?;

    Ok(StatusCode::ACCEPTED)
}

impl Intake {
    /// Records `report`, from `client`, when it may be recorded.
    ///
    /// A fault already known always may: it is a count on a row that exists.
    /// One nobody has seen must fit both the window's cap across every browser
    /// and the client's share, decided and recorded under [`ADMISSION_LOCK`]
    /// so reports arriving together cannot all pass one count.
    async fn record_browser_fault(
        &self,
        connection: &mut AsyncPgConnection,
        report: &Report,
        client: Option<IpAddr>,
    ) -> diesel::QueryResult<()> {
        let fingerprint = report.fingerprint();
        if seen(connection, &fingerprint).await? {
            return record(connection, report).await.map(|_outcome| ());
        }

        // Whether this report spent its client's share, which a failure to
        // record it gives back: the share is for faults recorded.
        let charged = AtomicBool::new(false);
        let recorded = connection
            .transaction::<(), diesel::result::Error, _>(async |transaction| {
                diesel::sql_query(format!("SELECT pg_advisory_xact_lock({ADMISSION_LOCK})"))
                    .execute(transaction)
                    .await?;
                // Another report may have introduced it while this one waited.
                if !seen(transaction, &fingerprint).await? {
                    if !self.admits(transaction, client).await? {
                        return Ok(());
                    }
                    charged.store(true, Ordering::Relaxed);
                }
                record(transaction, report).await.map(|_outcome| ())
            })
            .await;

        if recorded.is_err() && charged.into_inner() {
            self.inner.rate_limit.refund_client_quota(
                Budget::NewErrorReports,
                self.inner.new_faults_per_client,
                client,
            );
        }
        recorded
    }

    /// Whether a new fault from `client` fits the window's cap and then the
    /// client's share. Asked under [`ADMISSION_LOCK`].
    async fn admits(
        &self,
        connection: &mut AsyncPgConnection,
        client: Option<IpAddr>,
    ) -> diesel::QueryResult<bool> {
        // The window's cap first, so a report it drops never spends its
        // client's share: that visitor's next new fault is still heard.
        let introduced =
            new_since(connection, Source::Browser, Utc::now() - NEW_FAULT_WINDOW).await?;
        if introduced >= i64::from(self.inner.new_browser_faults) {
            tracing::warn!(
                report.introduced = introduced,
                "a new browser fault was dropped: browsers introduced {{report.introduced}} \
                 faults this hour, the most the window takes",
            );
            return Ok(false);
        }

        if self
            .inner
            .rate_limit
            .check_client_quota(
                Budget::NewErrorReports,
                self.inner.new_faults_per_client,
                client,
            )
            .is_err()
        {
            tracing::debug!(
                "a new browser fault was dropped: its client has introduced its share this hour",
            );
            return Ok(false);
        }

        Ok(true)
    }
}

/// What a person's report arrives as.
#[derive(Debug, Deserialize)]
struct UserReportBody {
    kind: UserReportKind,
    message: String,
    #[serde(default)]
    page: Option<String>,
    #[serde(default)]
    build: Option<String>,
    /// Where someone not signed in would like the reply; ignored for a
    /// signed-in report, whose reply goes to the account.
    #[serde(default)]
    email: Option<String>,
    /// The Turnstile widget's token, which someone not signed in must send.
    #[serde(default)]
    turnstile_token: Option<String>,
}

/// What a stored report answers with.
#[derive(Debug, Serialize)]
struct Submitted {
    id: Uuid,
}

/// `POST /reporting/user-reports`: feedback or a bug report.
async fn send_user_report(
    State(intake): State<Intake>,
    Client(client): Client,
    headers: HeaderMap,
    signed_in: Result<CurrentUser, ApiError>,
    Json(body): Json<UserReportBody>,
) -> Result<(StatusCode, Json<Submitted>), ApiError> {
    // Everything the report itself can be refused for is checked before
    // Turnstile, whose token is spent the moment it is verified.
    let mut report = NewUserReport::new(body.kind, &body.message)
        .map_err(|invalid| ApiError::validation(invalid.to_string()))?;
    if let Some(page) = &body.page {
        // Masked as a browser's fault report is: the route is as public.
        report = report.page(&intake.inner.deployment.mask(page));
    }
    if let Some(build) = &body.build {
        report = report.build(build);
    }
    if intake.inner.announce_without_message {
        report = report.announced_without_message();
    }
    if let Some(browser) = headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok())
    {
        report = report.browser(browser);
    }

    if let Some(user) = account_of(signed_in)? {
        report = report.account(user.id);
    } else {
        let email = body
            .email
            .as_deref()
            .map(str::trim)
            .filter(|email| !email.is_empty());
        if let Some(email) = email {
            let email = crate::auth::routes::validate_email(email)?;
            report = report.reply_to(&email);
        }

        let token = body
            .turnstile_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                ApiError::validation(
                    "Complete the check that you are a person, then send it again.",
                )
                .with_code(TURNSTILE_REQUIRED)
            })?;
        intake
            .inner
            .turnstile
            .verify(&intake.inner.credentials, token, client)
            .await
            .map_err(refused)?;
    }

    let mut connection = intake.inner.pool.get().await.map_err(|error| {
        tracing::warn!(
            error.message = %error,
            "a user report could not reach the database: {{error.message}}",
        );
        ApiError::unavailable("The report could not be sent right now. Try again in a minute.")
    })?;
    let id = submit_user_report(&mut connection, &report)
        .await
        .map_err(|error| {
            tracing::warn!(
                error.message = %error,
                "a user report could not be stored: {{error.message}}",
            );
            ApiError::unavailable("The report could not be sent right now. Try again in a minute.")
        })?;

    tracing::info!(
        report.id = %id,
        report.kind = report.kind().as_str(),
        "a {{report.kind}} report was sent: {{report.id}}",
    );
    Ok((StatusCode::ACCEPTED, Json(Submitted { id })))
}

/// The account sending a report, or `None` for someone not signed in.
///
/// An account still on an operator's temporary password is treated as not
/// signed in rather than refused: the form is how such a person says they are
/// stuck, and Turnstile still stands in front of it.
fn account_of(signed_in: Result<CurrentUser, ApiError>) -> Result<Option<User>, ApiError> {
    match signed_in {
        Ok(CurrentUser(user)) => Ok(Some(user)),
        Err(error)
            if error.status() == StatusCode::UNAUTHORIZED
                || error.code() == Some(PASSWORD_CHANGE_REQUIRED) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// What a person is told when their token was not accepted.
fn refused(refusal: Refusal) -> ApiError {
    match refusal {
        Refusal::Unconfigured => ApiError::unavailable(
            "Only signed-in accounts can send reports here. Sign in to send one.",
        )
        .with_code(TURNSTILE_UNCONFIGURED),
        Refusal::Failed => {
            ApiError::validation("The check that you are a person did not pass. Try it again.")
                .with_code(TURNSTILE_FAILED)
        }
        Refusal::Unavailable => ApiError::unavailable(
            "The check that you are a person could not be confirmed right now. Try again in a \
             minute.",
        )
        .with_code(TURNSTILE_UNAVAILABLE),
    }
}
