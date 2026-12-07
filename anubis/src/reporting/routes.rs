//! The routes browsers and people report through, mounted under `/reporting`.
//!
//! | Route | Who | What |
//! |---|---|---|
//! | `POST /reporting/errors` | Any browser, signed in or not | One fault a browser saw, recorded as a [`Source::Browser`] report |
//! | `POST /reporting/user-reports` | Anyone; someone not signed in passes Cloudflare Turnstile | Feedback or a bug report, filed as an issue of its own |
//!
//! Both are open to strangers, so both carry a budget per client, and each
//! bounds what it lets in on top of that:
//!
//! - **A fault nobody has seen** costs a row and maybe an issue, so a browser
//!   may introduce at most [`Budget::NewErrorReports`]' worth an hour, and all
//!   browsers together at most [`MAX_NEW_BROWSER_FAULTS`]. The second is set
//!   well under the hourly issue ceiling every fault shares, so browsers
//!   inventing stacks can never take the slots a server fault needs. A known
//!   fault is only ever counted.
//! - **A report from someone not signed in** is verified with Cloudflare
//!   Turnstile first, and refused whenever it cannot be.
//!
//! The error endpoint answers `202` whether a report was counted, filed, or
//! dropped by a bound: a browser does nothing with the difference, and a
//! stranger probing which faults exist learns nothing from it.

use std::convert::Infallible;
use std::fmt::{self, Debug, Formatter};
use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::header::USER_AGENT;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Extension, Json, Router};
use chrono::{TimeDelta, Utc};
use diesel_async::AsyncPgConnection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::browser::BrowserReport;
use super::source_maps::SourceMaps;
use super::turnstile::{Refusal, Turnstile};
use super::user_reports::{NewUserReport, UserReportKind, submit_user_report};
use super::{Report, Source, new_since, record, seen};
use crate::auth::{CurrentUser, PASSWORD_CHANGE_REQUIRED, User};
use crate::credentials::Credentials;
use crate::db::DbPool;
use crate::http::ApiError;
use crate::rate_limit::{Budget, RateLimiter};

/// How many faults nobody has seen all browsers together may introduce in
/// [`NEW_FAULT_WINDOW`].
///
/// Half of [`super::MAX_ISSUES_PER_WINDOW`], because every new fault may
/// become an issue and the ceiling is shared with the server's own faults: a
/// burst of invented browser stacks must leave the server half its slots. A
/// genuine frontend breakage with more distinct faults than this is heard in
/// the next window, when the faults it repeats are new again. Checked before
/// the insert rather than under a lock, so reports arriving together can pass
/// it by a few.
pub const MAX_NEW_BROWSER_FAULTS: i64 = 5;

/// The window [`MAX_NEW_BROWSER_FAULTS`] is counted over.
const NEW_FAULT_WINDOW: TimeDelta = TimeDelta::hours(1);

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
    source_maps: SourceMaps,
    turnstile: Turnstile,
}

impl Debug for Intake {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Intake")
            .field("source_maps", &self.inner.source_maps)
            .field("turnstile", &self.inner.turnstile)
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
    /// fingerprinted. Without it, stacks are filed as the browser sent them.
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

    /// The routes' shared state.
    #[must_use]
    pub fn build(self) -> Intake {
        Intake {
            inner: Arc::new(Inner {
                pool: self.pool,
                credentials: self.credentials,
                rate_limit: self.rate_limit,
                source_maps: self.source_maps,
                turnstile: self.turnstile,
            }),
        }
    }
}

/// The reporting routes, to mount under `/reporting`.
///
/// Carries the pool [`CurrentUser`] reads as an extension of its own, as the
/// auth router does, so a signed-in report is attributed to its account
/// wherever the router is mounted.
pub fn router(intake: Intake) -> Router {
    let errors = Router::new()
        .route(
            "/errors",
            post(report_error).layer(intake.inner.rate_limit.layer(Budget::ErrorReports)),
        )
        .layer(DefaultBodyLimit::max(ERROR_BODY_LIMIT));
    let user_reports = Router::new()
        .route(
            "/user-reports",
            post(send_user_report).layer(intake.inner.rate_limit.layer(Budget::UserReports)),
        )
        .layer(DefaultBodyLimit::max(USER_REPORT_BODY_LIMIT));

    let pool = intake.inner.pool.clone();
    errors
        .merge(user_reports)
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
    signed_in: Result<CurrentUser, ApiError>,
    Json(report): Json<BrowserReport>,
) -> Result<StatusCode, ApiError> {
    let browser = headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok());
    // Whoever it happened to, when the browser was signed in. A session that
    // cannot be read costs the report its account, never the report.
    let account = signed_in.ok().map(|CurrentUser(user)| user.id);
    let report = report
        .into_report(&intake.inner.source_maps, browser, account)
        .await
        .map_err(|invalid| ApiError::validation(invalid.to_string()))?;

    let mut connection = intake.inner.pool.get().await.map_err(|error| {
        tracing::warn!(
            error.message = %error,
            "a browser's error report could not reach the database: {{error.message}}",
        );
        ApiError::unavailable("The report could not be recorded right now.")
    })?;

    let recorded = async {
        if !intake.admits(&mut connection, &report, client).await? {
            return Ok(());
        }
        record(&mut connection, &report).await.map(|_outcome| ())
    };
    recorded.await.map_err(|error: diesel::result::Error| {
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
    /// Whether `report`, from `client`, may be recorded.
    ///
    /// A fault already known always may: it is a count on a row that exists.
    /// One nobody has seen must fit both the client's budget for new faults and
    /// the window's cap across every browser.
    async fn admits(
        &self,
        connection: &mut AsyncPgConnection,
        report: &Report,
        client: Option<IpAddr>,
    ) -> diesel::QueryResult<bool> {
        let fingerprint = report.fingerprint();
        if seen(connection, &fingerprint).await? {
            return Ok(true);
        }

        // The window's cap first, so a report it drops never spends its
        // client's share: that visitor's next new fault is still heard.
        let introduced =
            new_since(connection, Source::Browser, Utc::now() - NEW_FAULT_WINDOW).await?;
        if introduced >= MAX_NEW_BROWSER_FAULTS {
            tracing::warn!(
                report.fingerprint = %fingerprint,
                report.introduced = introduced,
                "a new browser fault was dropped: browsers introduced {{report.introduced}} \
                 faults this hour, the most the window takes",
            );
            return Ok(false);
        }

        if self
            .inner
            .rate_limit
            .check_client(Budget::NewErrorReports, client)
            .is_err()
        {
            tracing::debug!(
                report.fingerprint = %fingerprint,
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
    version: Option<String>,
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
        report = report.page(page);
    }
    if let Some(version) = &body.version {
        report = report.version(version);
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
