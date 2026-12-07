//! Outgoing webhooks: a team subscribes an endpoint, and events reach it.
//!
//! This is the publishing half of Bullet Train's outgoing webhooks, rebuilt on
//! the Postgres job queue. A team creates an endpoint in the Developers
//! section, names the event types it wants, and receives a signed POST for
//! every matching event, carrying **the same serialized shape the REST API
//! answers with**. One serializer, three consumers: the account UI, `/api/v1`,
//! and this.
//!
//! # Emitting
//!
//! [`emit`] is the whole producer surface. Generated model handlers call it
//! from the functions both their account and their `/api/v1` halves share, so
//! a record created through the browser and one created through a bearer token
//! produce byte-identical events:
//!
//! ```ignore
//! let view = ProjectView::one(connection, record).await?;
//! anubis::webhooks::emit(connection, team_id, "project.created", &view).await?;
//! ```
//!
//! The insert and both enqueues ride the caller's own `connection`, which is
//! the point of keeping the queue in Postgres: emitting inside the transaction
//! that wrote the record means a rolled-back write sends nothing, and a
//! committed write never loses its event. See `docs/jobs.md`.
//!
//! An event about one of the application's records goes out with
//! [`emit_about`] instead, which also reaches the endpoints filtered to that
//! record:
//!
//! ```ignore
//! let server = Resource::new("server", server_id);
//! anubis::webhooks::emit_about(connection, team_id, &server, "player.joined", &player).await?;
//! ```
//!
//! # Event types
//!
//! A scaffolded model's events are `<model>.<action>` in snake case, the model
//! singular: `project.created`, `project.updated`, `project.destroyed`. The
//! framework accepts those by their shape, since the catalog of models is the
//! application's; [`is_event_type`] is that check, and [`LIFECYCLE_ACTIONS`]
//! is the set of actions a scaffolded model emits. Any other event the
//! application emits is declared in its [`Events`], which accepts both kinds
//! through [`Events::is_event_type`] and says how each reads in a chat channel.
//!
//! # Formats and filters
//!
//! An endpoint takes each delivery in its [`Format`]: the payload as signed
//! JSON, or a message for a Discord or Slack channel, posted unsigned because
//! neither service verifies a signature. An endpoint may also be filtered to
//! one [`Resource`]: it then hears only what [`emit_about`] says about that
//! record. Both are fixed when the endpoint is created.
//!
//! # Delivering
//!
//! Each subscribed endpoint gets a `pending` delivery row and one
//! [`DeliverWebhook`] job. A [`Deliverer`] registered on a worker sends it in
//! the endpoint's format (see [`signature`] for the exact scheme a JSON
//! receiver verifies) and records the answer on the row. Failures retry on the
//! queue's backoff; a delivery that runs out of attempts is marked `dead` and
//! stays visible in the team's debugging screen.
//!
//! # Managing
//!
//! [`Endpoints`] is every operation on an endpoint under the application's
//! [`Options`], including the [`EndpointGate`] that may refuse a new one.
//! [`router_with`] serves it as the team-scoped subscription and debugging
//! routes, mounted alongside platform applications under `/developers`, and an
//! application's own routes call it directly.
//!
//! # Receiving
//!
//! The other half of webhooks, receiving a third party's events, is generated
//! rather than mounted: `anubis scaffold webhook <Provider>` writes the table,
//! the endpoint, and the processing job into the application. The one piece it
//! borrows from here is
//! [`signature::verify_hmac_sha256`], the provider-agnostic comparison every
//! publisher's scheme ends in. See `docs/webhooks.md`.

mod delivery;
mod endpoint;
mod endpoints;
mod events;
mod management;
mod options;
pub mod signature;

use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde::Serialize;
use uuid::Uuid;

use crate::jobs;
use crate::schema::{webhook_deliveries, webhook_endpoints};

#[doc(inline)]
pub use delivery::{DeliverWebhook, Deliverer, DeliveryStatus, QUEUE, WebhookDelivery};
#[doc(inline)]
pub use endpoint::{Format, Resource, WebhookEndpoint};
#[doc(inline)]
pub use endpoints::{
    CreatedEndpoint, DeliveryPage, ENDPOINT_GATE_UNAVAILABLE, ENDPOINT_REFUSED, EndpointUpdate,
    Endpoints, NewEndpoint, Scope,
};
#[doc(inline)]
pub use events::{EventType, Events, TEST_EVENT};
#[doc(inline)]
pub use management::{router, router_with};
#[doc(inline)]
pub use options::{Admission, Candidate, EndpointGate, GateError, GateFuture, Options};

// The staff channels post to the same two services and declare their events
// with the same `EventType`, so they share how a chat address is checked,
// shown, and kept out of an error, and how an event reads by default.
pub(crate) use delivery::sending_failure;
pub(crate) use endpoint::{hidden_address, is_shown_address, validate_destination};
pub(crate) use events::{is_declarable, render_declared};

/// The actions a scaffolded model emits, one per write it performs.
///
/// `destroyed` rather than `deleted`, matching Bullet Train and the framework's
/// own `Action::Destroy`, so the permission a write needs and the event it
/// produces are spelled the same way.
pub const LIFECYCLE_ACTIONS: [&str; 3] = ["created", "updated", "destroyed"];

/// Returns `true` when `candidate` is shaped like a model's lifecycle event.
///
/// The shape is `<model>.<action>`: a snake-case model name, a dot, and one of
/// [`LIFECYCLE_ACTIONS`]. The model half is not checked against anything,
/// because the catalog belongs to the application; what this catches is the
/// half the framework does define, so a subscription to `project.create` or
/// `Project.created` is refused at the point a person typed it rather than
/// silently receiving nothing forever. The events an application declares
/// beyond these are accepted by [`Events::is_event_type`], which consults its
/// declarations as well as this shape.
///
/// # Examples
/// ```
/// assert!(anubis::webhooks::is_event_type("project.created"));
/// assert!(anubis::webhooks::is_event_type("applied_tag.destroyed"));
/// assert!(!anubis::webhooks::is_event_type("project.create"));
/// assert!(!anubis::webhooks::is_event_type("Project.created"));
/// ```
#[must_use]
pub fn is_event_type(candidate: &str) -> bool {
    candidate.split_once('.').is_some_and(|(model, action)| {
        events::is_snake_segment(model) && LIFECYCLE_ACTIONS.contains(&action)
    })
}

/// Emits `event_type` to every active endpoint of `team_id` that wants it.
///
/// Writes one `pending` delivery per subscribed endpoint and enqueues one
/// delivery job per row, all through `connection`, so emission commits with
/// the write that caused it. Returns how many endpoints were notified, which
/// is zero for a team that has subscribed nothing: emitting is cheap and
/// unconditional, and the subscription is what decides whether anything
/// happens.
///
/// The event is about no record in particular, so it reaches the team's
/// unfiltered endpoints only. An event about one record goes out with
/// [`emit_about`].
///
/// `payload` is serialized once, and every endpoint receives those exact
/// bytes. Pass the same view the REST API answers with, so a receiver reading
/// the published OpenAPI document already knows the shape.
///
/// # Errors
/// Returns the underlying query error when a lookup or an insert fails, and a
/// [`diesel::result::Error::SerializationError`] when `payload` will not
/// render as JSON. Returning a query error is deliberate: the caller is
/// already inside a Diesel transaction, so the failure joins the rollback of
/// the write it belongs to rather than needing an error type of its own.
///
/// # Examples
/// ```ignore
/// connection
///     .transaction::<_, diesel::result::Error, _>(async |connection| {
///         let record = insert_project(connection).await?;
///         anubis::webhooks::emit(connection, team_id, "project.created", &record).await?;
///         Ok(record)
///     })
///     .await?;
/// ```
pub async fn emit(
    connection: &mut AsyncPgConnection,
    team_id: Uuid,
    event_type: &str,
    payload: &impl Serialize,
) -> QueryResult<usize> {
    let subscribed = subscribers(connection, team_id, None, event_type).await?;
    if subscribed.is_empty() {
        return Ok(0);
    }

    let payload = serde_json::to_value(payload)
        .map_err(|source| diesel::result::Error::SerializationError(Box::new(source)))?;
    queue_deliveries(connection, subscribed, event_type, &payload).await
}

/// Emits `event_type` about `resource` to every active endpoint of `team_id` that wants it.
///
/// Reaches the team's unfiltered endpoints, exactly as [`emit`] does, and the
/// endpoints filtered to this one record. An endpoint filtered to another
/// record hears nothing of it. Everything else [`emit`] says holds here.
///
/// # Errors
/// As [`emit`].
///
/// # Examples
/// ```ignore
/// let server = anubis::webhooks::Resource::new("server", server.id);
/// anubis::webhooks::emit_about(connection, team_id, &server, "server.started", &view).await?;
/// ```
pub async fn emit_about(
    connection: &mut AsyncPgConnection,
    team_id: Uuid,
    resource: &Resource,
    event_type: &str,
    payload: &impl Serialize,
) -> QueryResult<usize> {
    let subscribed = subscribers(connection, team_id, Some(resource), event_type).await?;
    if subscribed.is_empty() {
        return Ok(0);
    }

    let payload = serde_json::to_value(payload)
        .map_err(|source| diesel::result::Error::SerializationError(Box::new(source)))?;
    queue_deliveries(connection, subscribed, event_type, &payload).await
}

/// Removes every endpoint filtered to `resource`, deliveries included.
///
/// Call it where the application deletes the record, inside the same
/// transaction: an endpoint about a record that no longer exists would never
/// hear anything again, and its deliveries name a record nobody can open.
/// Returns how many endpoints went.
///
/// # Errors
/// Returns the underlying query error when the delete fails.
pub async fn forget_resource(
    connection: &mut AsyncPgConnection,
    resource: &Resource,
) -> QueryResult<usize> {
    diesel::delete(
        webhook_endpoints::table
            .filter(webhook_endpoints::resource_kind.eq(&resource.kind))
            .filter(webhook_endpoints::resource_id.eq(resource.id)),
    )
    .execute(connection)
    .await
}

/// The active endpoints of `team_id` that want `event_type` about `resource`.
///
/// The team always filters first; the resource only narrows. An endpoint with
/// no filter hears every event of its team, and an endpoint with one hears
/// only the events about that record, never an event about nothing.
async fn subscribers(
    connection: &mut AsyncPgConnection,
    team_id: Uuid,
    resource: Option<&Resource>,
    event_type: &str,
) -> QueryResult<Vec<Uuid>> {
    let query = webhook_endpoints::table
        .filter(webhook_endpoints::team_id.eq(team_id))
        .filter(webhook_endpoints::active.eq(true))
        .filter(webhook_endpoints::event_types.contains(vec![event_type.to_owned()]))
        .select(webhook_endpoints::id)
        .into_boxed();

    let query = match resource {
        None => query.filter(webhook_endpoints::resource_kind.is_null()),
        Some(resource) => query.filter(
            webhook_endpoints::resource_kind
                .is_null()
                .or(webhook_endpoints::resource_kind
                    .eq(&resource.kind)
                    .and(webhook_endpoints::resource_id.eq(resource.id))),
        ),
    };

    query.load(connection).await
}

/// Writes one pending delivery per endpoint and queues a job for each.
///
/// Every endpoint receives the same serialized `payload`.
async fn queue_deliveries(
    connection: &mut AsyncPgConnection,
    subscribed: Vec<Uuid>,
    event_type: &str,
    payload: &serde_json::Value,
) -> QueryResult<usize> {
    let rows: Vec<delivery::NewWebhookDelivery<'_>> = subscribed
        .into_iter()
        .map(|webhook_endpoint_id| delivery::NewWebhookDelivery {
            webhook_endpoint_id,
            event_type,
            payload,
        })
        .collect();

    let queued: Vec<Uuid> = diesel::insert_into(webhook_deliveries::table)
        .values(&rows)
        .returning(webhook_deliveries::id)
        .get_results(connection)
        .await?;

    for delivery_id in &queued {
        jobs::enqueue_query(
            connection,
            &DeliverWebhook {
                delivery_id: *delivery_id,
            },
        )
        .await?;
    }

    Ok(queued.len())
}

#[cfg(test)]
mod tests {
    use super::{LIFECYCLE_ACTIONS, is_event_type};

    #[test]
    fn every_lifecycle_action_makes_a_valid_event_type() {
        for action in LIFECYCLE_ACTIONS {
            let event_type = format!("creative_concept.{action}");
            assert!(is_event_type(&event_type), "{event_type} must be valid");
        }
    }

    #[test]
    fn a_typo_in_either_half_is_refused() {
        for candidate in [
            "",
            "project",
            "project.",
            ".created",
            "project.create",
            "project.deleted",
            "Project.created",
            "project name.created",
            "project-name.created",
            "_project.created",
            "project_.created",
            "project.created.twice",
        ] {
            assert!(!is_event_type(candidate), "{candidate:?} must be refused");
        }
    }
}
