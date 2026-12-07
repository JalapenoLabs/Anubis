//! The application's handle on its teams' webhook endpoints.
//!
//! [`Endpoints`] is every operation on an endpoint, under the application's
//! [`Options`]: subscribing one (and asking the gate), listing, changing,
//! removing, reading its deliveries, redelivering, and sending it a test. The
//! framework's Developers routes are a thin layer over it, and so is any route
//! an application writes itself, such as a server's own webhook settings
//! guarded by the application's own permission:
//!
//! ```ignore
//! async fn create_server_webhook(
//!     State(state): State<AppState>,
//!     Path(server_id): Path<Uuid>,
//!     Json(request): Json<anubis::webhooks::NewEndpoint>,
//! ) -> Result<impl IntoResponse, ApiError> {
//!     let server = load_server_for(&state, server_id, "server.settings.edit").await?;
//!     let scope = Scope::resource(server.team_id, Resource::new("server", server.id));
//!     let created = state.endpoints.create(&scope, request).await?;
//!     Ok((StatusCode::CREATED, Json(created)))
//! }
//! ```
//!
//! Every call takes a [`Scope`]: a team, or a team and one of its records.
//! Within a resource scope an endpoint is created filtered to that record, and
//! only that record's endpoints are found, so a route for one server answers
//! `404` for another server's endpoint exactly as for one that does not exist.

use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::delivery::{self, DeliverWebhook, WebhookDelivery};
use super::endpoint::{self, Format, Resource, WebhookEndpoint, WebhookEndpointChanges};
use super::events::{Events, TEST_EVENT};
use super::options::{Admission, Candidate, Options};
use crate::auth::secret_box::SecretKey;
use crate::config::AppConfig;
use crate::db::DbPool;
use crate::http::{ApiError, ListParams, Pagination};
use crate::jobs;
use crate::schema::{webhook_deliveries, webhook_endpoints};

/// The error code a `402` carries when the application's gate refused an endpoint.
pub const ENDPOINT_REFUSED: &str = "webhook_endpoint_refused";

/// The error code a `503` carries when the application's gate could not decide.
pub const ENDPOINT_GATE_UNAVAILABLE: &str = "webhook_endpoint_gate_unavailable";

/// Which of a team's endpoints a call may reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    team_id: Uuid,
    resource: Option<Resource>,
}

impl Scope {
    /// Every endpoint of `team_id`, filtered or not.
    #[must_use]
    pub fn team(team_id: Uuid) -> Self {
        Self {
            team_id,
            resource: None,
        }
    }

    /// Only the endpoints of `team_id` filtered to `resource`.
    ///
    /// An endpoint created in this scope is filtered to `resource`.
    #[must_use]
    pub fn resource(team_id: Uuid, resource: Resource) -> Self {
        Self {
            team_id,
            resource: Some(resource),
        }
    }

    /// The team whose endpoints are in reach.
    #[must_use]
    pub fn team_id(&self) -> Uuid {
        self.team_id
    }

    /// The record the scope narrows to, when it narrows.
    #[must_use]
    pub fn filter(&self) -> Option<&Resource> {
        self.resource.as_ref()
    }
}

/// A request to subscribe an endpoint, as a route receives it.
#[derive(Debug, Clone, Deserialize)]
pub struct NewEndpoint {
    /// Where to deliver: the receiver's URL, or a Discord or Slack webhook's.
    pub url: String,
    /// What the team calls the subscription. Blank is none.
    #[serde(default)]
    pub description: Option<String>,
    /// The event types to receive.
    pub event_types: Vec<String>,
    /// What each delivery is. Signed JSON when absent.
    #[serde(default)]
    pub format: Format,
}

/// A change to an endpoint, each absent field meaning "leave it alone".
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EndpointUpdate {
    /// A new destination.
    #[serde(default)]
    pub url: Option<String>,
    /// A new description; blank clears it.
    #[serde(default)]
    pub description: Option<String>,
    /// A new set of event types.
    #[serde(default)]
    pub event_types: Option<Vec<String>>,
    /// Pauses or resumes the endpoint.
    #[serde(default)]
    pub active: Option<bool>,
}

/// A newly subscribed endpoint, and its signing secret this once.
#[derive(Debug, Clone, Serialize)]
pub struct CreatedEndpoint {
    /// The endpoint as it is now stored.
    pub webhook_endpoint: WebhookEndpoint,
    /// A JSON endpoint's signing secret, shown exactly once; only its sealed
    /// form is kept. `None` for a Discord or Slack endpoint, which is posted
    /// unsigned.
    pub secret: Option<String>,
}

/// One page of an endpoint's delivery log, newest first.
#[derive(Debug, Clone, Serialize)]
pub struct DeliveryPage {
    /// The deliveries on this page.
    pub webhook_deliveries: Vec<WebhookDelivery>,
    /// Where this page sits in the whole log.
    pub pagination: Pagination,
}

/// Every operation on a team's webhook endpoints, under the application's options.
///
/// Cheap to clone: the pool is a handle, the key is 32 bytes, and the options
/// share their gate.
#[derive(Clone)]
pub struct Endpoints {
    pool: DbPool,
    key: SecretKey,
    /// Whether a plain `http://` destination, or a chat format pointed
    /// anywhere, may be subscribed: outside production only.
    allow_insecure: bool,
    options: Options,
}

impl std::fmt::Debug for Endpoints {
    /// Written by hand: the pool is not `Debug`, and the key must never print.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoints")
            .field("allow_insecure", &self.allow_insecure)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Endpoints {
    /// Manages endpoints in `pool`, sealing credentials with the configured key.
    #[must_use]
    pub fn new(pool: DbPool, config: &AppConfig, options: Options) -> Self {
        Self {
            pool,
            key: config.secret_key.clone(),
            allow_insecure: !config.environment.is_production(),
            options,
        }
    }

    /// The events this application declares, for a settings screen to list.
    #[must_use]
    pub fn events(&self) -> &Events {
        self.options.declared_events()
    }

    /// Subscribes an endpoint within `scope`, once the application's gate admits it.
    ///
    /// # Errors
    /// `400` naming the rule a URL or an event type broke, `402` with the
    /// gate's reason when it refused, `503` when the gate could not decide,
    /// and `500` when the database fails.
    pub async fn create(
        &self,
        scope: &Scope,
        request: NewEndpoint,
    ) -> Result<CreatedEndpoint, ApiError> {
        let destination =
            endpoint::validate_destination(&request.url, request.format, self.allow_insecure)
                .map_err(ApiError::validation)?;
        let event_types = self.accepted_event_types(request.event_types)?;
        let description = request
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        self.admit(Candidate {
            team_id: scope.team_id,
            resource: scope.filter(),
            format: request.format,
            event_types: &event_types,
        })
        .await?;

        let mut connection = self.pool.get().await.map_err(log_internal)?;
        let (webhook_endpoint, secret) = endpoint::create(
            &mut connection,
            &self.key,
            endpoint::Creation {
                team_id: scope.team_id,
                destination: &destination,
                format: request.format,
                resource: scope.filter(),
                description,
                event_types: &event_types,
            },
        )
        .await
        .map_err(log_internal)?;

        Ok(CreatedEndpoint {
            webhook_endpoint,
            secret,
        })
    }

    /// Every endpoint in `scope`, oldest first.
    ///
    /// # Errors
    /// `500` when the database fails.
    pub async fn list(&self, scope: &Scope) -> Result<Vec<WebhookEndpoint>, ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        let mut query = webhook_endpoints::table
            .filter(webhook_endpoints::team_id.eq(scope.team_id))
            .select(WebhookEndpoint::as_select())
            .order(webhook_endpoints::created_at.asc())
            .then_order_by(webhook_endpoints::id.asc())
            .into_boxed();
        if let Some(resource) = scope.filter() {
            query = query
                .filter(webhook_endpoints::resource_kind.eq(&resource.kind))
                .filter(webhook_endpoints::resource_id.eq(resource.id));
        }

        query.load(&mut connection).await.map_err(log_internal)
    }

    /// One endpoint in `scope`.
    ///
    /// # Errors
    /// `404` when no endpoint in reach has that id, which is what another
    /// team's endpoint, or another record's, answers too; `500` when the
    /// database fails.
    pub async fn find(
        &self,
        scope: &Scope,
        endpoint_id: Uuid,
    ) -> Result<WebhookEndpoint, ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        find(&mut connection, scope, endpoint_id).await
    }

    /// Changes an endpoint's destination, events, description, or whether it is live.
    ///
    /// Its format and its resource filter are fixed at creation. New event
    /// types pass the application's gate again, as at creation. A Discord or
    /// Slack endpoint whose `url` comes back as it is shown, its secret segment
    /// hidden, keeps the address it has, so a form that round-trips the shown
    /// value changes nothing.
    ///
    /// # Errors
    /// `400` naming the rule a URL or an event type broke, `402` or `503` as
    /// [`Endpoints::create`] when new event types meet the gate, `404` as
    /// [`Endpoints::find`], and `500` when the database fails.
    pub async fn update(
        &self,
        scope: &Scope,
        endpoint_id: Uuid,
        update: EndpointUpdate,
    ) -> Result<WebhookEndpoint, ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        let existing = find(&mut connection, scope, endpoint_id).await?;

        let resubmitted_shown = !existing.format.is_signed()
            && update
                .url
                .as_deref()
                .is_some_and(|url| endpoint::is_shown_address(url, &existing.url));
        let (url, secret) = match update.url {
            Some(url) if !resubmitted_shown => {
                let destination =
                    endpoint::validate_destination(&url, existing.format, self.allow_insecure)
                        .map_err(ApiError::validation)?;
                let (shown, sealed) =
                    endpoint::destination_changes(&self.key, existing.format, &destination);
                (Some(shown), sealed)
            }
            _ => (None, None),
        };
        let event_types = match update.event_types {
            None => None,
            Some(requested) => Some(self.accepted_event_types(requested)?),
        };
        // The gate decided on the events as well as the record and the format,
        // so a change of events asks it again; the other two never change.
        if let Some(changed) = event_types
            .as_ref()
            .filter(|changed| **changed != existing.event_types)
        {
            let resource = existing.resource();
            self.admit(Candidate {
                team_id: existing.team_id,
                resource: resource.as_ref(),
                format: existing.format,
                event_types: changed,
            })
            .await?;
        }
        let description = update.description.map(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });

        endpoint::update(
            &mut connection,
            existing,
            WebhookEndpointChanges {
                url,
                secret,
                description,
                event_types,
                active: update.active,
            },
        )
        .await
        .map_err(log_internal)
    }

    /// Removes an endpoint, and its deliveries with it.
    ///
    /// # Errors
    /// `404` as [`Endpoints::find`], and `500` when the database fails.
    pub async fn delete(&self, scope: &Scope, endpoint_id: Uuid) -> Result<(), ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        let existing = find(&mut connection, scope, endpoint_id).await?;

        // The deliveries cascade with the endpoint: a subscription that is gone
        // has no history worth keeping, and the team asked for it to be gone.
        diesel::delete(webhook_endpoints::table.find(existing.id))
            .execute(&mut connection)
            .await
            .map_err(log_internal)?;

        Ok(())
    }

    /// One page of an endpoint's delivery log, newest first.
    ///
    /// # Errors
    /// `404` as [`Endpoints::find`], and `500` when the database fails.
    pub async fn deliveries(
        &self,
        scope: &Scope,
        endpoint_id: Uuid,
        params: &ListParams,
    ) -> Result<DeliveryPage, ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        // Resolving the endpoint through the scope is what scopes the
        // deliveries; an id out of reach is a 404 before any delivery is read.
        let existing = find(&mut connection, scope, endpoint_id).await?;

        let total_items: i64 = webhook_deliveries::table
            .filter(webhook_deliveries::webhook_endpoint_id.eq(existing.id))
            .count()
            .get_result(&mut connection)
            .await
            .map_err(log_internal)?;

        let webhook_deliveries: Vec<WebhookDelivery> = webhook_deliveries::table
            .filter(webhook_deliveries::webhook_endpoint_id.eq(existing.id))
            // Newest first, which is the only order a delivery log is read in.
            .order(webhook_deliveries::created_at.desc())
            .then_order_by(webhook_deliveries::id.asc())
            .limit(params.limit())
            .offset(params.offset())
            .select(WebhookDelivery::as_select())
            .load(&mut connection)
            .await
            .map_err(log_internal)?;

        Ok(DeliveryPage {
            webhook_deliveries,
            pagination: Pagination::new(params, total_items),
        })
    }

    /// Queues a fresh attempt of one delivery, leaving the original's history alone.
    ///
    /// # Errors
    /// `404` when the endpoint is out of reach or the delivery is not its,
    /// and `500` when the database fails.
    pub async fn redeliver(
        &self,
        scope: &Scope,
        endpoint_id: Uuid,
        delivery_id: Uuid,
    ) -> Result<WebhookDelivery, ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        let existing = find(&mut connection, scope, endpoint_id).await?;

        let original: WebhookDelivery = webhook_deliveries::table
            .filter(webhook_deliveries::id.eq(delivery_id))
            .filter(webhook_deliveries::webhook_endpoint_id.eq(existing.id))
            .select(WebhookDelivery::as_select())
            .first(&mut connection)
            .await
            .optional()
            .map_err(log_internal)?
            .ok_or_else(ApiError::not_found)?;

        // A fresh row rather than a reset one: the first attempt's history is
        // what the team is looking at when they press the button, and
        // overwriting it would answer their question by erasing it.
        queue(
            &mut connection,
            existing.id,
            &original.event_type,
            &original.payload,
        )
        .await
    }

    /// Sends an endpoint a test event, whatever it subscribes to and paused or not.
    ///
    /// The test is an ordinary delivery of [`TEST_EVENT`], queued like any
    /// other, so it is signed, rendered, retried, and logged exactly as a real
    /// event would be, and the answer reads in the delivery log.
    ///
    /// # Errors
    /// `404` as [`Endpoints::find`], and `500` when the database fails.
    pub async fn send_test(
        &self,
        scope: &Scope,
        endpoint_id: Uuid,
    ) -> Result<WebhookDelivery, ApiError> {
        let mut connection = self.pool.get().await.map_err(log_internal)?;
        let existing = find(&mut connection, scope, endpoint_id).await?;

        let payload = json!({
            "test": true,
            "webhook_endpoint_id": existing.id,
        });
        queue(&mut connection, existing.id, TEST_EVENT, &payload).await
    }

    /// Asks the application's gate, when there is one, about `candidate`.
    async fn admit(&self, candidate: Candidate<'_>) -> Result<(), ApiError> {
        let Some(gate) = self.options.endpoint_gate() else {
            return Ok(());
        };

        match gate.admit(candidate).await {
            Ok(Admission::Admit) => Ok(()),
            Ok(Admission::Refuse(reason)) => {
                tracing::info!(
                    team.id = %candidate.team_id,
                    webhook.format = %candidate.format,
                    webhook.refusal = %reason,
                    "the application refused a webhook endpoint: {{webhook.refusal}}",
                );
                Err(ApiError::payment_required(reason).with_code(ENDPOINT_REFUSED))
            }
            Err(error) => {
                tracing::error!(
                    team.id = %candidate.team_id,
                    error.message = %error,
                    "the webhook endpoint gate could not decide: {{error.message}}",
                );
                Err(ApiError::unavailable(
                    "We could not check whether this endpoint may be created. Try again.",
                )
                .with_code(ENDPOINT_GATE_UNAVAILABLE))
            }
        }
    }

    /// Normalizes and checks a submitted event type list.
    ///
    /// Duplicates collapse, blanks are dropped, and a type the application
    /// cannot publish is refused by name: a subscription to `project.create`
    /// would otherwise sit there receiving nothing, and nobody would find out
    /// until they went looking for an event that never arrived.
    fn accepted_event_types(&self, requested: Vec<String>) -> Result<Vec<String>, ApiError> {
        let mut accepted: Vec<String> = Vec::with_capacity(requested.len());

        for candidate in requested {
            let candidate = candidate.trim().to_owned();
            if candidate.is_empty() {
                continue;
            }
            if !self.events().is_event_type(&candidate) {
                return Err(ApiError::validation(format!(
                    "{candidate:?} is not an event type. Event types are \
                     <model>.<action>, where the action is one of {}, or an \
                     event this application declares.",
                    super::LIFECYCLE_ACTIONS.join(", "),
                )));
            }
            if !accepted.contains(&candidate) {
                accepted.push(candidate);
            }
        }

        Ok(accepted)
    }
}

/// Loads one endpoint in `scope`, answering `404` when it is out of reach.
async fn find(
    connection: &mut AsyncPgConnection,
    scope: &Scope,
    endpoint_id: Uuid,
) -> Result<WebhookEndpoint, ApiError> {
    let mut query = webhook_endpoints::table
        .filter(webhook_endpoints::id.eq(endpoint_id))
        .filter(webhook_endpoints::team_id.eq(scope.team_id))
        .select(WebhookEndpoint::as_select())
        .into_boxed();
    if let Some(resource) = scope.filter() {
        query = query
            .filter(webhook_endpoints::resource_kind.eq(&resource.kind))
            .filter(webhook_endpoints::resource_id.eq(resource.id));
    }

    query
        .first(connection)
        .await
        .optional()
        .map_err(log_internal)?
        .ok_or_else(ApiError::not_found)
}

/// Writes a pending delivery and queues its job, in one transaction.
async fn queue(
    connection: &mut AsyncPgConnection,
    endpoint_id: Uuid,
    event_type: &str,
    payload: &serde_json::Value,
) -> Result<WebhookDelivery, ApiError> {
    connection
        .transaction::<WebhookDelivery, diesel::result::Error, _>(async |connection| {
            let queued: WebhookDelivery = diesel::insert_into(webhook_deliveries::table)
                .values(delivery::NewWebhookDelivery {
                    webhook_endpoint_id: endpoint_id,
                    event_type,
                    payload,
                })
                .returning(WebhookDelivery::as_returning())
                .get_result(connection)
                .await?;

            jobs::enqueue_query(
                connection,
                &DeliverWebhook {
                    delivery_id: queued.id,
                },
            )
            .await?;

            Ok(queued)
        })
        .await
        .map_err(log_internal)
}

fn log_internal(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(
        error.message = %error,
        "a webhook endpoint operation failed: {{error.message}}",
    );
    ApiError::internal()
}

#[cfg(test)]
mod tests {
    use super::{Endpoints, NewEndpoint, Scope};
    use crate::webhooks::{EventType, Events, Format, Options, Resource};

    fn endpoints(events: Events) -> Endpoints {
        let config = crate::config::AppConfig::from_lookup(|name| match name {
            "ANUBIS_ENV" => Some("test".to_owned()),
            _ => None,
        })
        .expect("test config must parse");
        // A pool that never connects: building one opens nothing, and these
        // tests stop before the database.
        let manager = diesel_async::pooled_connection::AsyncDieselConnectionManager::<
            diesel_async::AsyncPgConnection,
        >::new("postgres://unused@127.0.0.1:9/unused");
        let pool = crate::db::DbPool::builder(manager)
            .build()
            .expect("an unconnected pool builds");
        Endpoints::new(pool, &config, Options::new().events(events))
    }

    #[test]
    fn event_types_are_trimmed_deduplicated_and_ordered_as_submitted() {
        let accepted = endpoints(Events::new())
            .accepted_event_types(vec![
                "  project.created  ".to_owned(),
                String::new(),
                "project.updated".to_owned(),
                "project.created".to_owned(),
            ])
            .expect("valid types must be accepted");

        assert_eq!(accepted, vec!["project.created", "project.updated"]);
    }

    #[test]
    fn an_unrecognized_event_type_is_refused_by_name() {
        let error = endpoints(Events::new())
            .accepted_event_types(vec!["project.create".to_owned()])
            .expect_err("a typo must be refused");

        assert!(error.message().contains("project.create"), "{error:?}");
        assert!(error.message().contains("created"), "{error:?}");
    }

    #[test]
    fn a_declared_event_is_accepted_only_where_it_was_declared() {
        let declared = Events::new().declare(EventType::new("server.started", "Started", "x"));
        endpoints(declared)
            .accepted_event_types(vec!["server.started".to_owned()])
            .expect("a declared event is subscribable");

        endpoints(Events::new())
            .accepted_event_types(vec!["server.started".to_owned()])
            .expect_err("an undeclared event is not");
    }

    #[test]
    fn a_resource_scope_names_its_record() {
        let team_id = uuid::Uuid::new_v4();
        let resource = Resource::new("server", uuid::Uuid::new_v4());

        assert_eq!(Scope::team(team_id).filter(), None);
        let scope = Scope::resource(team_id, resource.clone());
        assert_eq!(scope.team_id(), team_id);
        assert_eq!(scope.filter(), Some(&resource));
    }

    #[test]
    fn a_new_endpoint_is_signed_json_unless_it_says_otherwise() {
        let request: NewEndpoint = serde_json::from_value(serde_json::json!({
            "url": "https://example.com/hooks",
            "event_types": ["project.created"],
        }))
        .expect("the minimal request parses");
        assert_eq!(request.format, Format::Json);

        let request: NewEndpoint = serde_json::from_value(serde_json::json!({
            "url": "https://discord.com/api/webhooks/1/x",
            "event_types": ["project.created"],
            "format": "discord",
        }))
        .expect("a chat request parses");
        assert_eq!(request.format, Format::Discord);
    }
}
