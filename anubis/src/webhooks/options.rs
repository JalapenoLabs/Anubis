//! What an application declares and plugs into its outgoing webhooks.
//!
//! [`Options`] carries two things, both optional:
//!
//! - the [`Events`] the application declares beyond its models' lifecycle
//!   events, with how each reads in a chat channel;
//! - an [`EndpointGate`], the application's say over whether a new endpoint
//!   may exist at all. A product that sells webhooks as an add-on refuses an
//!   endpoint for a resource that has not bought it, and the person sees the
//!   reason with a `402`.
//!
//! The same options go to the management routes, to [`super::Endpoints`] for
//! the application's own routes, and to the [`super::Deliverer`], so every
//! surface that creates an endpoint passes the gate and every delivery renders
//! from the same declarations.

use std::fmt::{self, Debug, Display, Formatter};
use std::pin::Pin;
use std::sync::Arc;

use uuid::Uuid;

use super::endpoint::{Format, Resource};
use super::events::Events;

/// What an application plugs into its outgoing webhooks.
///
/// Empty by default, which is exactly the framework's behaviour without it:
/// lifecycle events only, and every well-formed endpoint admitted.
///
/// ```ignore
/// let options = anubis::webhooks::Options::new()
///     .events(server_events())
///     .gate(WebhooksAddOn::new(pool.clone()));
/// ```
#[derive(Debug, Clone, Default)]
pub struct Options {
    events: Events,
    gate: Option<Arc<dyn EndpointGate>>,
}

impl Options {
    /// No declared events and no gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Accepts and renders the events `events` declares.
    #[must_use]
    pub fn events(mut self, events: Events) -> Self {
        self.events = events;
        self
    }

    /// Asks `gate` before any endpoint is created.
    #[must_use]
    pub fn gate(mut self, gate: impl EndpointGate) -> Self {
        self.gate = Some(Arc::new(gate));
        self
    }

    /// The declared events.
    #[must_use]
    pub fn declared_events(&self) -> &Events {
        &self.events
    }

    /// The gate new endpoints pass, when the application set one.
    pub(super) fn endpoint_gate(&self) -> Option<&dyn EndpointGate> {
        self.gate.as_deref()
    }
}

/// An endpoint a team is asking to create, as the gate sees it.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    /// The team that would own the endpoint.
    pub team_id: Uuid,
    /// The one record it would hear about, or `None` for every event of the
    /// team, which a gate selling per-record add-ons will want to refuse too.
    pub resource: Option<&'a Resource>,
    /// What its deliveries would be.
    pub format: Format,
    /// The event types it would subscribe to, already validated.
    pub event_types: &'a [String],
}

/// What an [`EndpointGate`] decided about one candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Admission {
    /// The endpoint may be created.
    Admit,
    /// The endpoint may not be created. The reason is shown to the person
    /// asking, with a `402 Payment Required`, so it should say what to do:
    /// "Webhooks on a home server need the webhooks add-on."
    Refuse(String),
}

/// What an [`EndpointGate`] call returns.
pub type GateFuture<'a> = Pin<Box<dyn Future<Output = Result<Admission, GateError>> + Send + 'a>>;

/// Decides whether a team may create an endpoint.
///
/// The framework asks once per new endpoint, after the request is validated
/// and before anything is written, on every surface that creates one: the
/// Developers routes and an application's own routes through
/// [`super::Endpoints`]. It asks again when an endpoint's event types change,
/// with the endpoint's own team, record, and format. Its format and its
/// resource filter cannot change, and its address, description, and whether
/// it is live do not ask, so nothing the gate decided on changes without it.
///
/// A gate decides entitlement (has this record bought webhooks, may this
/// format be used), not counts: it is asked outside the transaction that
/// writes the endpoint, so two requests at once can both be admitted. A limit
/// on how many endpoints a record may have belongs in the application's own
/// route, under a lock it holds across its count and its call to
/// [`super::Endpoints::create`].
///
/// Boxed rather than an `async fn`, because a trait with one is not
/// dyn-compatible and this is only useful behind `dyn`.
pub trait EndpointGate: Debug + Send + Sync + 'static {
    /// Decides whether `candidate` may be created.
    ///
    /// # Errors
    /// A [`GateError`] when the gate could not decide, such as a database it
    /// could not reach. The endpoint is not created and the person is told to
    /// try again with a `503`, so a gate never has to guess in the endpoint's
    /// favor.
    fn admit<'a>(&'a self, candidate: Candidate<'a>) -> GateFuture<'a>;
}

/// A shared gate is a gate, so one value can serve several routers.
impl<Gate: EndpointGate + ?Sized> EndpointGate for Arc<Gate> {
    fn admit<'a>(&'a self, candidate: Candidate<'a>) -> GateFuture<'a> {
        (**self).admit(candidate)
    }
}

/// Why an [`EndpointGate`] could not decide.
///
/// The message is logged on the server at `ERROR` and never shown to the
/// person asking, who reads a generic "try again".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateError {
    message: String,
}

impl GateError {
    /// A failure described by `message`, for the server's log.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The description the gate gave.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl Display for GateError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GateError {}
