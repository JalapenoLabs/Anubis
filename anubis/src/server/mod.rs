//! The production serve path every Anubis application boots through.
//!
//! [`serve`] is the whole story: it mounts the liveness and readiness probes,
//! wraps the application's router in the framework's middleware, binds the
//! configured address, and serves until the process is asked to stop. An
//! application's `main` composes routers and calls it once.
//!
//! ```no_run
//! # async fn boot(
//! #     app: axum::Router,
//! #     pool: anubis::db::DbPool,
//! #     config: &anubis::config::AppConfig,
//! # ) {
//! anubis::server::serve(app, pool, config)
//!     .await
//!     .expect("the server terminated unexpectedly");
//! # }
//! ```
//!
//! # The middleware stack
//!
//! [`harden`] applies these, listed outermost first. The order is a decision,
//! not an accident: every layer below the request id is logged with it, and
//! every layer above the timeout still stamps its headers on the response a
//! timeout produces.
//!
//! 1. **Request id.** Each request is assigned a fresh UUID, carried in the
//!    tracing span, returned as `x-request-id`, and available to handlers as a
//!    [`RequestId`] extension. An inbound `x-request-id` is overwritten rather
//!    than honored: the id is the server's own correlation handle, and a caller
//!    that could choose it could make two unrelated requests share one.
//! 2. **Client origin.** The client's address, user agent and the location
//!    its browser reported, left on the request as an
//!    [`origin::ClientOrigin`] extension the audit log copies onto every event
//!    the request records. See [`origin`] for what is trusted and why.
//! 3. **Tracing.** One event per completed request, inside a span carrying the
//!    method, the matched route, the path, the query (decoded and masked as an
//!    error report masks text), the id, and the account once a session or a
//!    connected client's token resolves it, at `INFO` (`WARN` for a `5xx`).
//!    Error reports copy the span; see [`crate::reporting`].
//! 4. **Security headers.** See [`headers`] for the policy and its reasoning.
//! 5. **CORS**, only when `CORS_ALLOWED_ORIGINS` names origins. Unset means no
//!    CORS headers at all, which is the strictest posture a browser honors.
//! 6. **Compression.** Responses a client said it accepts compressed are
//!    compressed, brotli or gzip; see below.
//! 7. **Request timeout**, innermost, so the response it produces still
//!    receives an id and the security headers on its way out. A route an
//!    application declared untimed through [`Hardening::untimed`] is passed
//!    through without it; see below.
//!
//! # Untimed routes
//!
//! The timeout is a backstop against a handler that never finishes, and it
//! assumes a request is mostly the server's work. An upload is the opposite:
//! the handler spends its time waiting for the client's bytes, and how long
//! that takes is the client's uplink, not the server's doing. Held to the
//! timeout, a large upload over a slow connection is abandoned part way with a
//! `503` blaming the server, which is wrong twice.
//!
//! So an application may declare, per route, that the request's duration is
//! the client's: [`Hardening::untimed`] names a method and the route as the
//! router matched it (`POST` and `/account/submissions`, say), and
//! [`harden_with`] or [`serve_with`] carries the list. Such a route is still
//! bounded, by everything else: the size the handler accepts, the chunk at a
//! time it reads, and the [`SHUTDOWN_DRAIN`] a stopping server gives it. What
//! it is not bounded by is a clock, which is why the declaration is per route
//! and never a knob on the timeout itself: a handler that reads a bounded body
//! in bounded pieces is safe without one, and nothing else is.
//!
//! An event stream needs no declaration. The timeout clocks the handler,
//! which for an upload includes reading the client's body, and for a stream
//! ends the moment the stream is open and its head is sent. The body that
//! follows is never timed, so a stream lives as long as its client listens,
//! while its opening (the session check, the authorization, the replay read)
//! stays bounded like any other request. The stream bounds itself from there:
//! a lifetime, a heartbeat, and the drain below.
//!
//! # Compression
//!
//! One layer covers everything the server sends: the JavaScript bundle and the
//! stylesheet a cold page load pulls, `index.html`, and every JSON body the API
//! answers with. Text compresses by roughly three to four times, and on the
//! first load of an application that is most of what the browser waits for.
//!
//! The layer sits below CORS and the security headers, so a compressed response
//! leaves with the same headers and the same request id as any other, and above
//! the timeout, so it sees every route including the single-page-application
//! fallback. Compression is negotiated, never assumed: a client that sends no
//! `accept-encoding` gets the bytes as they were, and every compressed response
//! carries `vary: accept-encoding` so a shared cache keeps the variants apart.
//!
//! What is left alone is as deliberate as what is not. Responses under 32
//! bytes, where a compression header costs more than the body saves; images and
//! anything else already compressed; and server-sent event streams, which must
//! flush per event, the realtime streams among them. A response that arrives
//! already encoded, a precompressed file straight off disk among them, passes
//! through untouched.
//!
//! # Sessions
//!
//! [`harden`] also puts the session store `SESSION_STORE` chose on every
//! request, once, for every router the application composed, so the session
//! cookie means the same thing on every route: Postgres by default, Redis when
//! configured. That is the whole of opting in; no router is built differently.
//! A Redis store connects on its first command, so [`serve`] asks it whether it
//! can hold sessions before binding, and refuses to start, naming
//! `SESSION_STORE`, when Redis does not answer, is older than 7.0, or may evict
//! keys; it logs a warning when Redis persists less than an append-only file.
//! A deployment that cannot check a session cannot serve anyone signed in, and
//! finding out at the first request would mean every sign-in failing instead
//! of one boot. An application that
//! pairs [`harden`] with [`serve_with_shutdown`] skips that check, and its
//! Redis store connects on the first request that needs it. See
//! `docs/sessions.md`.
//!
//! # Shutdown
//!
//! `SIGTERM` (the signal an orchestrator sends first) and ctrl-c both start a
//! graceful shutdown: the listener stops accepting immediately and in-flight
//! requests get [`SHUTDOWN_DRAIN`] to finish. Windows has no `SIGTERM`, so
//! ctrl-c is the whole story there.
//!
//! A long-lived response would hold the drain for its whole window, so the
//! moment it starts, [`serve_with_shutdown`] tells every request it serves:
//! an open [`crate::realtime::EventStream`] ends at once, and its client
//! resumes against whichever instance answers next.
//!
//! Applications that must coordinate shutdown with something else, a
//! [`crate::jobs::Worker`] above all, drive both from one signal with
//! [`serve_with_shutdown`].
//!
//! # Probes
//!
//! `GET /healthz` answers liveness: it touches nothing, so it fails only when
//! the process itself is gone. `GET /readyz` answers readiness: it checks out a
//! database connection under a short timeout and answers `503` when it cannot.
//! Point an orchestrator's restart policy at `/healthz` and its traffic gate at
//! `/readyz`, so a database blip drains traffic instead of restarting pods.

mod headers;
mod health;
pub mod origin;

use std::backtrace::{Backtrace, BacktraceStatus};
use std::fmt::{self, Display, Formatter};
use std::net::SocketAddr;
use std::time::Duration;

use std::sync::Arc;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderName, HeaderValue, Method, Response};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::{Extension, Router};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tower_http::compression::CompressionLayer;
use tower_http::trace::{MakeSpan, OnResponse, TraceLayer};
use tracing::Span;
use uuid::Uuid;

use crate::auth::session::{self, Sessions};
use crate::config::AppConfig;
use crate::db::DbPool;
use crate::http::ApiError;

#[doc(inline)]
pub use headers::{CorsConfig, CspConfig};

/// The directive vocabulary `CSP_ALLOWED_SOURCES` is validated against.
///
/// Configuration is the only caller; applications name directives in that
/// variable rather than in code.
pub(crate) use headers::extendable_directive;

/// The policy the API reference page sends instead of the application's.
///
/// The one response in the framework that overrides the policy; see
/// [`headers`] for why, and what it widens.
pub(crate) use headers::api_reference_policy;

/// The probe routes, for the manifest test that keeps the route table honest.
///
/// Applications get them from [`harden`], so nothing outside tests needs this.
#[cfg(test)]
pub(crate) use health::router as health_router;

/// How long one request may run before the server gives up on it.
///
/// Generous on purpose: an avatar upload decodes and re-encodes an image, and
/// the file handling that follows it will be slower still. The value is a
/// backstop against a request that will never finish, not a latency budget, so
/// it sits far above anything a healthy handler takes. Lowering it below the
/// slowest legitimate handler turns a slow success into a failure.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long in-flight requests get to finish once shutdown starts.
///
/// Sized to fit inside Kubernetes' default 30-second `terminationGracePeriod`,
/// so the process exits on its own terms rather than being killed mid-response.
/// A request that started just before the signal and wants the full
/// [`REQUEST_TIMEOUT`] is therefore cut short, which is deliberate: by then the
/// traffic gate has already stopped sending work, and a deploy that waits on
/// one straggler is a deploy that hangs.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(25);

/// The header carrying a request's id back to the caller.
const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// The id one request carries through the logs and back to its caller.
///
/// Every response carries it as `x-request-id`. Error bodies stay generic, so
/// this is the handle that ties a user's report to the log line that explains
/// it. Handlers read it with `Extension<RequestId>` when they want to name it
/// in an event of their own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestId(String);

impl RequestId {
    /// Mints a fresh id.
    fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    /// Returns the id as it appears in the header and in the logs.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for RequestId {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Binds the configured address and serves until the process is asked to stop.
///
/// Applies everything [`harden`] does and drains on `SIGTERM` or ctrl-c; see
/// the module docs.
///
/// # Errors
/// Returns an [`Error`] when the session store `SESSION_STORE` chose does not
/// answer, when the address cannot be bound, or when the accept loop fails.
pub async fn serve(router: Router, pool: DbPool, config: &AppConfig) -> Result<(), Error> {
    serve_with(router, pool, config, Hardening::default()).await
}

/// [`serve`], with what [`harden_with`] takes beyond the router.
///
/// # Errors
/// As [`serve`].
pub async fn serve_with(
    router: Router,
    pool: DbPool,
    config: &AppConfig,
    hardening: Hardening,
) -> Result<(), Error> {
    // Before binding, so a deployment that cannot check a session never
    // accepts a request it would have to fail; see the module docs.
    let sessions = Sessions::from_config(config);
    sessions.verify().await.map_err(|source| {
        Error::new(
            "SESSION_STORE is redis, and the Redis REDIS_URL names cannot keep sessions",
            ErrorSource::Sessions(source),
        )
    })?;
    tracing::info!(
        session.store = %config.session_store,
        "sessions are kept in {{session.store}}",
    );

    let app = stack(router, pool, config, hardening, sessions);

    let configured = config.server.socket_addr();
    let listener = TcpListener::bind(configured).await.map_err(|source| {
        Error::new("failed to bind the server address", ErrorSource::Io(source))
    })?;

    // The bound address, which differs from the configured one only when the
    // port was 0 and the kernel picked it.
    let address = listener.local_addr().unwrap_or(configured);
    tracing::info!(
        server.address = %address,
        app.environment = %config.environment,
        framework.version = crate::VERSION,
        "server listening on {{server.address}}",
    );

    serve_with_shutdown(listener, app, shutdown_signal()).await
}

/// Serves a prepared application on `listener` until `shutdown` resolves.
///
/// The escape hatch behind [`serve`], for applications that shut something
/// else down alongside the server, a [`crate::jobs::Worker`] above all. Pass
/// the app through [`harden`] first; nothing here adds middleware.
///
/// Once `shutdown` resolves the listener closes at once and in-flight requests
/// get [`SHUTDOWN_DRAIN`] to finish, after which the server returns anyway.
/// Every request it serves can hear that moment, so an open event stream ends
/// then rather than holding the drain until the window runs out.
///
/// ```no_run
/// # async fn boot(app: axum::Router, listener: tokio::net::TcpListener) {
/// let (stop, stopped) = tokio::sync::watch::channel(());
/// let mut worker_signal = stopped.clone();
///
/// anubis::server::serve_with_shutdown(listener, app, async move {
///     let _stopped = worker_signal.changed().await;
/// })
/// .await
/// .expect("the server terminated unexpectedly");
/// # let _ = stop;
/// # }
/// ```
///
/// # Errors
/// Returns an [`Error`] when the accept loop fails.
pub async fn serve_with_shutdown(
    listener: TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    let (drain_started, drain_starts) = oneshot::channel();
    let (draining, drain) = watch::channel(false);
    let app = app.layer(Extension(Drain(drain)));

    // Connect info, not just the router: the framework's rate limits charge
    // each request to the address it arrived from, which only the accept loop
    // knows. See `crate::rate_limit`.
    let serving = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        // Long-lived responses end first, so the drain below waits on the
        // requests that are actually finishing rather than on open streams.
        draining.send_replace(true);
        // The receiver is gone only if the server already stopped, in which
        // case there is nothing left to drain.
        let _ignored = drain_started.send(());
    })
    .into_future();
    let mut serving = std::pin::pin!(serving);

    tokio::select! {
        finished = &mut serving => return finished.map_err(stopped),
        _started = drain_starts => {}
    }

    tracing::info!(
        server.drain_ms = SHUTDOWN_DRAIN.as_millis(),
        "shutting down: the listener is closed and in-flight requests have {{server.drain_ms}}ms",
    );

    match tokio::time::timeout(SHUTDOWN_DRAIN, serving).await {
        Ok(finished) => finished.map_err(stopped),
        Err(_elapsed) => {
            tracing::warn!(
                server.drain_ms = SHUTDOWN_DRAIN.as_millis(),
                "the {{server.drain_ms}}ms drain window expired with requests still in flight; \
                 exiting anyway",
            );
            Ok(())
        }
    }
}

/// The server's word that it has started to drain.
///
/// [`serve_with_shutdown`] puts one on every request it serves. A response
/// that lives as long as its client wants, an event stream above all, listens
/// for it and ends, because the drain exists for requests that are finishing
/// and a stream is never finishing. A router served some other way carries
/// none, and its streams end the way the connection does.
#[derive(Debug, Clone)]
pub(crate) struct Drain(watch::Receiver<bool>);

impl Drain {
    /// Resolves once the server has stopped accepting and begun its drain.
    pub(crate) async fn started(&mut self) {
        // A sender that is gone is a server that is gone, which is a drain too.
        let _started = self.0.wait_for(|started| *started).await;
    }

    /// Whether the drain has started, without waiting for it.
    pub(crate) fn has_started(&self) -> bool {
        // `has_changed` fails only once the sender is gone, and a sender that
        // is gone is a server that is gone, which is a drain too.
        *self.0.borrow() || self.0.has_changed().is_err()
    }
}

/// What an application tells [`harden_with`] beyond its router.
///
/// Today that is the routes whose duration is the client's rather than the
/// server's, which the request timeout leaves alone; see the module docs.
/// [`Hardening::default`] declares none, which is what [`harden`] and
/// [`serve`] use.
#[derive(Debug, Clone, Default)]
pub struct Hardening {
    untimed: Vec<Untimed>,
    /// The timeout every timed route is held to; [`REQUEST_TIMEOUT`] outside
    /// the tests that prove the untimed path by making the timed one short.
    timeout: Option<Duration>,
}

impl Hardening {
    /// No untimed routes: the stack as [`serve`] applies it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares a route the request timeout leaves alone.
    ///
    /// `route` is the path as the router matches it, parameters included
    /// (`/account/uploads/{upload_id}`), and the full path under any nesting.
    /// Only a request the router matched to exactly that route and `method`
    /// is untimed; a near miss is timed like any other.
    ///
    /// Declare only a route that reads a bounded body in bounded pieces: the
    /// clock is the one bound such a route gives up, so it has to keep the
    /// others.
    #[must_use]
    pub fn untimed(mut self, method: Method, route: impl Into<String>) -> Self {
        self.untimed.push(Untimed {
            method,
            route: route.into(),
        });
        self
    }

    /// Whether the timeout leaves this request alone.
    fn leaves_alone(&self, request: &Request) -> bool {
        let Some(matched) = request.extensions().get::<MatchedPath>() else {
            return false;
        };
        self.untimed
            .iter()
            .any(|untimed| untimed.method == request.method() && untimed.route == matched.as_str())
    }

    /// Holds timed routes to `timeout` instead of [`REQUEST_TIMEOUT`].
    ///
    /// For the tests alone: a proof that an untimed route outlives the timeout
    /// has to be able to wait the timeout out, and thirty seconds per test is
    /// not a proof anybody runs.
    #[cfg(test)]
    fn timed_at(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// One route the request timeout leaves alone.
#[derive(Debug, Clone)]
struct Untimed {
    method: Method,
    route: String,
}

/// Wraps an application's router in the framework's production middleware.
///
/// Mounts the probes described in the module docs, applies the middleware
/// stack listed there, and puts the configured session store on every
/// request. [`serve`] calls this; call it directly only to drive the same
/// application from somewhere else, such as an integration test.
///
/// # Panics
/// Panics outside a tokio runtime when `SESSION_STORE` is redis, because the
/// store's connection is supervised by a task spawned here. Building a router
/// to serve already happens inside one.
pub fn harden(router: Router, pool: DbPool, config: &AppConfig) -> Router {
    harden_with(router, pool, config, Hardening::default())
}

/// [`harden`], with what an application declares beyond its router.
///
/// # Panics
/// As [`harden`].
pub fn harden_with(
    router: Router,
    pool: DbPool,
    config: &AppConfig,
    hardening: Hardening,
) -> Router {
    stack(
        router,
        pool,
        config,
        hardening,
        Sessions::from_config(config),
    )
}

/// The stack [`harden_with`] describes, around a session store already built.
///
/// Split out so [`serve_with`] can prove its store answers before serving
/// with that same store, rather than building a second one.
fn stack(
    router: Router,
    pool: DbPool,
    config: &AppConfig,
    hardening: Hardening,
    sessions: Sessions,
) -> Router {
    // Each call wraps what came before, so the last layer is the outermost.
    // The stack is documented outermost-first in the module docs; read this
    // bottom to top to match it. The session store goes on the application's
    // routes alone, since the probes never read a session.
    let app = router
        .layer(Extension(sessions))
        .merge(health::router(pool))
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(hardening),
            enforce_timeout,
        ))
        // Above the timeout so it covers every route, including the SPA
        // fallback, and below the header layers so a compressed response is
        // stamped like any other. See the module docs for what it skips.
        .layer(CompressionLayer::new());
    let app = headers::allow_cross_origin(app, config);
    let app = headers::secure(app, config);

    let app = app.layer(
        TraceLayer::new_for_http()
            .make_span_with(RequestSpan)
            // The span already names the request; one event per completed
            // request keeps a busy log readable.
            .on_request(())
            .on_response(LogResponse)
            // A 5xx is already reported by `LogResponse` at WARN, and the
            // handler that produced it logged the cause.
            .on_failure(()),
    );
    origin::layer(app, config).layer(axum::middleware::from_fn(assign_request_id))
}

/// Assigns each request an id, and returns it in the response.
async fn assign_request_id(mut request: Request, next: Next) -> Response<axum::body::Body> {
    let id = RequestId::new();
    let header =
        HeaderValue::from_str(id.as_str()).expect("a UUID renders as a valid header value");

    // The request carries the same id the response will, so an inner layer
    // reading the header and a handler reading the extension always agree.
    request.headers_mut().insert(X_REQUEST_ID, header.clone());
    request.extensions_mut().insert(id);

    let mut response = next.run(request).await;
    response.headers_mut().insert(X_REQUEST_ID, header);
    response
}

/// Abandons a request that has run longer than [`REQUEST_TIMEOUT`], unless
/// its route was declared untimed.
///
/// Dropping the handler's future is what a timeout means in async Rust: the
/// work stops at its next await point, and any open transaction rolls back
/// when its connection returns to the pool.
///
/// The route is read off the request as the router matched it, which is why
/// this layer sits inside the router rather than around it: an untimed route
/// is named by its pattern, and a layer outside the router sees only the path
/// a client typed.
async fn enforce_timeout(
    State(hardening): State<Arc<Hardening>>,
    request: Request,
    next: Next,
) -> Response<axum::body::Body> {
    if hardening.leaves_alone(&request) {
        return next.run(request).await;
    }
    let timeout = hardening.timeout.unwrap_or(REQUEST_TIMEOUT);
    match tokio::time::timeout(timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_elapsed) => {
            tracing::warn!(
                http.request.timeout_ms = timeout.as_millis(),
                "the request exceeded the {{http.request.timeout_ms}}ms timeout and was abandoned",
            );
            // 503 rather than 408: 408 says the *client* was too slow to send
            // its request, which is the opposite of what happened. 503 says
            // this server could not answer in time and the caller may retry,
            // which is exactly the situation.
            ApiError::unavailable("The server took too long to answer this request.")
                .into_response()
        }
    }
}

/// The request span's field naming the account the request acts for.
///
/// Empty when the span is made, because the account is not known until a
/// session or a connected client's token resolves it inside the handler.
/// `CurrentUser`, `SignedIn` and `oauth_server::Bearer` record it; a route
/// that resolves an account some other way, such as from a one-time upload
/// URL's row, records the id the same way, so an error report from later in
/// the request names who it happened to. An id, never an address:
///
/// ```ignore
/// tracing::Span::current().record(
///     anubis::server::ENDUSER_ID_FIELD,
///     tracing::field::display(account_id),
/// );
/// ```
pub const ENDUSER_ID_FIELD: &str = "enduser.id";

/// Names each request in the log, so every event under it carries its id.
///
/// The span is also what an error report says about the request it happened
/// in ([`crate::reporting::ErrorLayer`] copies it), so it carries everything a
/// report needs to name who and where: the method, the route the router
/// matched, the path, the query decoded and masked, the request id, and two
/// fields recorded later, the account ([`ENDUSER_ID_FIELD`]) and the source
/// the request's routes are reported under
/// ([`crate::reporting::report_as`]). A field recorded on a span that did not
/// declare it is silently dropped, which is why both are declared empty here.
#[derive(Debug, Clone, Copy)]
struct RequestSpan;

impl<B> MakeSpan<B> for RequestSpan {
    fn make_span(&mut self, request: &axum::http::Request<B>) -> Span {
        let id = request
            .extensions()
            .get::<RequestId>()
            .map_or("-", RequestId::as_str);
        // The tracing layer is laid over the router rather than around it, so
        // the request has been routed by now. A request no route matched has
        // no route, and its path says what it asked for.
        let route = request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str);
        // Masked here rather than where a report is built, because the span is
        // also every log line the request writes.
        let query = request.uri().query().map(crate::reporting::redact_query);

        tracing::info_span!(
            "http.request",
            http.request.method = %request.method(),
            http.route = route,
            url.path = %request.uri().path(),
            url.query = query.as_deref(),
            request.id = id,
            enduser.id = tracing::field::Empty,
            reporting.source = tracing::field::Empty,
        )
    }
}

/// Logs one event per completed request, inside its span.
#[derive(Debug, Clone, Copy)]
struct LogResponse;

impl<B> OnResponse<B> for LogResponse {
    fn on_response(self, response: &Response<B>, latency: Duration, _span: &Span) {
        let status = response.status().as_u16();
        let duration = latency.as_millis();

        if response.status().is_server_error() {
            tracing::warn!(
                http.response.status_code = status,
                http.server.request.duration_ms = duration,
                "request failed with {{http.response.status_code}} in \
                 {{http.server.request.duration_ms}}ms",
            );
        } else {
            tracing::info!(
                http.response.status_code = status,
                http.server.request.duration_ms = duration,
                "request answered {{http.response.status_code}} in \
                 {{http.server.request.duration_ms}}ms",
            );
        }
    }
}

/// Resolves when the process is asked to stop.
///
/// `SIGTERM` is what an orchestrator sends before it kills a container, and
/// ctrl-c is what a developer sends. Windows has neither `SIGTERM` nor the
/// rest of the POSIX signal set, so ctrl-c is the whole story there.
async fn shutdown_signal() {
    let interrupt = async {
        if let Err(source) = tokio::signal::ctrl_c().await {
            tracing::error!(
                error.message = %source,
                "could not listen for ctrl-c, so it will not drain: {{error.message}}",
            );
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};

        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(source) => {
                tracing::error!(
                    error.message = %source,
                    "could not listen for SIGTERM, so a deploy will not drain: {{error.message}}",
                );
                std::future::pending::<()>().await;
            }
        }
    };

    // Windows has no SIGTERM; tokio maps the console close events onto ctrl-c.
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = interrupt => tracing::info!(
            signal.name = "ctrl-c",
            "received {{signal.name}}: draining",
        ),
        () = terminate => tracing::info!(
            signal.name = "SIGTERM",
            "received {{signal.name}}: draining",
        ),
    }
}

/// Renders an accept-loop failure as this module's error.
fn stopped(source: std::io::Error) -> Error {
    Error::new("the server stopped", ErrorSource::Io(source))
}

/// The server could not start, could not bind its address, or its accept loop
/// failed.
#[derive(Debug)]
pub struct Error {
    context: &'static str,
    source: ErrorSource,
    backtrace: Backtrace,
}

/// What went wrong underneath an [`Error`].
#[derive(Debug)]
enum ErrorSource {
    /// Binding or accepting failed.
    Io(std::io::Error),
    /// The configured session store did not answer at boot, or cannot hold
    /// sessions.
    Sessions(session::Error),
}

impl ErrorSource {
    /// The underlying error, whichever kind it is.
    fn as_error(&self) -> &(dyn std::error::Error + 'static) {
        match self {
            Self::Io(source) => source,
            Self::Sessions(source) => source,
        }
    }
}

impl Error {
    fn new(context: &'static str, source: ErrorSource) -> Self {
        // A session store error carries its own backtrace and prints it, so
        // capturing a second one here would print two, back to back.
        let backtrace = match source {
            ErrorSource::Io(_) => Backtrace::capture(),
            ErrorSource::Sessions(_) => Backtrace::disabled(),
        };
        Self {
            context,
            source,
            backtrace,
        }
    }

    /// Returns `true` when the boot stopped because the session store the
    /// configuration chose did not answer, or cannot hold sessions.
    ///
    /// A deployment problem: `REDIS_URL` names a Redis that is down,
    /// unreachable from here, older than 7.0, or free to evict keys, while
    /// `SESSION_STORE` keeps sessions there.
    #[must_use]
    pub fn is_session_store(&self) -> bool {
        matches!(self.source, ErrorSource::Sessions(_))
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.source.as_error())?;
        if self.backtrace.status() == BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_error())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use axum::routing::{get, post};
    use diesel_async::AsyncPgConnection;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use tower::ServiceExt as _;

    use super::{
        Drain, Hardening, REQUEST_TIMEOUT, RequestId, SHUTDOWN_DRAIN, harden_with,
        serve_with_shutdown,
    };
    use crate::config::AppConfig;
    use crate::db::DbPool;

    /// A pool that never reaches a database; building one performs no I/O.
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

    /// A handler that takes longer than the test's timeout.
    async fn slow() -> &'static str {
        tokio::time::sleep(Duration::from_millis(120)).await;
        "done"
    }

    async fn status_of(app: &Router, method: Method, path: &str) -> StatusCode {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .expect("a well-formed request");
        app.clone()
            .oneshot(request)
            .await
            .expect("the service answers")
            .status()
    }

    #[tokio::test]
    async fn an_untimed_route_outlives_the_timeout_and_nothing_else_does() {
        let router = Router::new()
            .route("/slow", get(slow))
            .route("/uploads/{upload_id}", post(slow).get(slow))
            .nest("/account", Router::new().route("/entries", post(slow)));
        let hardening = Hardening::new()
            .untimed(Method::POST, "/uploads/{upload_id}")
            .untimed(Method::POST, "/account/entries")
            .timed_at(Duration::from_millis(30));
        let app = harden_with(router, unreachable_pool(), &config(), hardening);

        // The declared route and method, under nesting too.
        assert_eq!(
            status_of(&app, Method::POST, "/uploads/abc").await,
            StatusCode::OK
        );
        assert_eq!(
            status_of(&app, Method::POST, "/account/entries").await,
            StatusCode::OK
        );
        // The same route under another method, and any other route, are timed.
        assert_eq!(
            status_of(&app, Method::GET, "/uploads/abc").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            status_of(&app, Method::GET, "/slow").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    /// A body that keeps arriving for four times the test's timeout.
    async fn trickle() -> Body {
        let chunks = futures_util::stream::unfold(0_u8, |sent| async move {
            if sent == 4 {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
            Some((
                Ok::<_, std::convert::Infallible>(vec![b'a' + sent]),
                sent + 1,
            ))
        });
        Body::from_stream(chunks)
    }

    #[tokio::test]
    async fn a_streamed_body_outlives_the_timeout_without_a_declaration() {
        // The timeout clocks the handler, and a stream's handler answers at
        // once. What an event stream relies on, pinned: were the timeout ever
        // to clock bodies, every stream would be cut thirty seconds in.
        let router = Router::new().route("/stream", get(trickle));
        let app = harden_with(
            router,
            unreachable_pool(),
            &config(),
            Hardening::new().timed_at(Duration::from_millis(30)),
        );

        let request = Request::builder()
            .uri("/stream")
            .body(Body::empty())
            .expect("a well-formed request");
        let response = app.oneshot(request).await.expect("the service answers");
        assert_eq!(response.status(), StatusCode::OK);

        let body = http_body_util::BodyExt::collect(response.into_body())
            .await
            .expect("the whole body arrives")
            .to_bytes();
        assert_eq!(&*body, b"abcd");
    }

    /// Waits for the server to start draining, then says so.
    async fn wait_for_drain(axum::Extension(mut drain): axum::Extension<Drain>) -> &'static str {
        drain.started().await;
        "drained"
    }

    #[tokio::test]
    async fn a_request_hears_the_drain_start_and_the_server_stops_without_waiting_it_out() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port must be available");
        let address = listener.local_addr().expect("the listener is bound");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let serving = tokio::spawn(serve_with_shutdown(
            listener,
            Router::new().route("/wait", get(wait_for_drain)),
            async move {
                let _stopped = stopped.await;
            },
        ));

        let mut connection = tokio::net::TcpStream::connect(address)
            .await
            .expect("the server accepts");
        connection
            .write_all(b"GET /wait HTTP/1.1\r\nhost: test\r\n\r\n")
            .await
            .expect("the request is written");
        // Give the request time to reach its handler before shutdown starts.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _stopping = stop.send(());

        let mut answer = Vec::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), connection.read_to_end(&mut answer)).await;
        assert!(
            read.is_ok(),
            "the response must not wait out the drain window"
        );
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.contains("drained"), "got: {answer}");

        let finished = tokio::time::timeout(Duration::from_secs(5), serving)
            .await
            .expect("the server stops well inside its drain window");
        finished
            .expect("the serve task does not panic")
            .expect("the server stops cleanly");
    }

    #[tokio::test]
    async fn a_route_nobody_declared_is_timed_by_default() {
        let router = Router::new().route("/slow", get(slow));
        let app = harden_with(
            router,
            unreachable_pool(),
            &config(),
            Hardening::new().timed_at(Duration::from_millis(30)),
        );

        assert_eq!(
            status_of(&app, Method::GET, "/slow").await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn ids_are_unique_and_render_as_they_are_logged() {
        let first = RequestId::new();
        let second = RequestId::new();

        assert_ne!(first, second);
        assert_eq!(first.to_string(), first.as_str());
        // A UUID, which is what makes it safe to put in a header verbatim.
        assert_eq!(first.as_str().len(), 36);
    }

    #[test]
    fn the_drain_window_fits_inside_a_default_grace_period() {
        // The whole point of the constant: a bounded drain that finishes
        // before an orchestrator loses patience and kills the process.
        assert!(SHUTDOWN_DRAIN < std::time::Duration::from_secs(30));
        assert!(SHUTDOWN_DRAIN <= REQUEST_TIMEOUT);
    }
}
