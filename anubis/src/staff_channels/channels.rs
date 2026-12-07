//! [`StaffChannels`]: every operation on a staff channel, for the routes and an application's own.
//!
//! The operator routes in [`super::router`] are a thin layer over this
//! handle, and its worker registration ([`StaffChannels::deliver`]) is the
//! other half of it. Each operation answers an [`ApiError`] a handler returns
//! as it is, the way `anubis::webhooks::Endpoints` does.

use std::fmt::{self, Debug, Formatter};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;
use uuid::Uuid;

use super::channel::{ChannelRow, Kind, StaffChannel, credential_name};
use super::delivery::{DeliverStaffChannel, DeliveryRow, lock};
use super::events::{Events, TEST_EVENT};
use super::{DEFAULT_NOTIFICATION_HREF, SUBJECT};
use crate::audit;
use crate::config::AppConfig;
use crate::credentials::Credentials;
use crate::db::DbPool;
use crate::http::{ApiError, ListParams, Pagination};
use crate::jobs;
use crate::reporting::redact;
use crate::roles::RoleSet;
use crate::schema::{staff_channel_deliveries, staff_channels};
use crate::webhooks::{EventType, hidden_address, is_shown_address, validate_destination};

/// The longest name a channel may have, in characters.
const MAX_NAME_LENGTH: usize = 100;

/// How long one post may take, connection included, before it counts as failed.
///
/// The client's own bound; every post also carries it as its timeout.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

/// The deployment's staff channels: managing them, and posting to them.
///
/// Cloning is cheap: every clone shares one pool, one HTTP client, and one
/// event registry. Build it once in the composition root and hand it to the
/// routes and to the worker.
#[derive(Clone)]
pub struct StaffChannels {
    pub(super) inner: Arc<Inner>,
}

pub(super) struct Inner {
    pub(super) pool: DbPool,
    pub(super) credentials: Credentials,
    pub(super) events: Events,
    pub(super) roles: RoleSet,
    pub(super) http: reqwest::Client,
    /// Whether an address may be plain `http` and any host, outside production.
    pub(super) allow_insecure: bool,
    pub(super) notification_href: String,
}

impl Debug for StaffChannels {
    /// Names what can be named: the pool and the HTTP client are not `Debug`.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaffChannels")
            .field("events", &self.inner.events)
            .field("allow_insecure", &self.inner.allow_insecure)
            .field("notification_href", &self.inner.notification_href)
            .finish_non_exhaustive()
    }
}

/// Builds [`StaffChannels`]: which events exist, and where operators' notices lead.
pub struct Builder {
    pool: DbPool,
    credentials: Credentials,
    roles: RoleSet,
    allow_insecure: bool,
    events: Events,
    notification_href: String,
}

impl Debug for Builder {
    /// Names what can be named: the pool is not `Debug`.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("events", &self.events)
            .field("allow_insecure", &self.allow_insecure)
            .field("notification_href", &self.notification_href)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Offers these events to channels instead of the framework's alone.
    ///
    /// Start from [`Events::framework`] and [`Events::declare`] the
    /// application's own.
    #[must_use]
    pub fn events(mut self, events: Events) -> Self {
        self.events = events;
        self
    }

    /// Where an operator's notice about a paused channel leads.
    ///
    /// Defaults to [`DEFAULT_NOTIFICATION_HREF`], the starter's screen.
    #[must_use]
    pub fn notification_href(mut self, href: impl Into<String>) -> Self {
        self.notification_href = href.into();
        self
    }

    /// The handle the routes and the worker share.
    ///
    /// # Panics
    /// Panics if the HTTP client cannot be built, which means the process has
    /// no usable TLS backend and nothing it does over the network would work.
    #[must_use]
    pub fn build(self) -> StaffChannels {
        StaffChannels {
            inner: Arc::new(Inner {
                pool: self.pool,
                credentials: self.credentials,
                events: self.events,
                roles: self.roles,
                http: reqwest::Client::builder()
                    .timeout(CLIENT_TIMEOUT)
                    // A redirect would carry the message to a host the channel
                    // never named.
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .expect("the HTTP client must build"),
                allow_insecure: self.allow_insecure,
                notification_href: self.notification_href,
            }),
        }
    }
}

/// A channel to add: its name, service, address, and the events it receives.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewStaffChannel {
    /// What operators call it.
    pub name: String,
    /// The service it is on.
    pub kind: Kind,
    /// The whole webhook address, as the service copies it.
    pub address: String,
    /// The events it receives; may be empty.
    #[serde(default)]
    pub event_types: Vec<String>,
}

/// What an operator changes about a channel; anything absent stays as it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaffChannelUpdate {
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new address. The address the channel shows, sent back, changes nothing.
    #[serde(default)]
    pub address: Option<String>,
    /// A new set of events, replacing the old.
    #[serde(default)]
    pub event_types: Option<Vec<String>>,
    /// `false` pauses the channel, `true` resumes it.
    #[serde(default)]
    pub active: Option<bool>,
}

/// One delivery, as a channel's log shows it.
#[derive(Debug, Clone, Serialize)]
pub struct StaffChannelDelivery {
    /// The delivery's id.
    pub id: Uuid,
    /// The event it carries.
    pub event_type: String,
    /// What the registry calls the event.
    pub label: String,
    /// The message's title as it reads in the channel, redacted.
    pub title: String,
    /// `pending`, `failed`, `sent`, `folded`, `dead`, or `skipped`.
    pub status: String,
    /// Posts made so far.
    pub attempts: i32,
    /// The HTTP status the service last answered, when it answered.
    pub response_status: Option<i32>,
    /// What went wrong last, in the service's words.
    pub last_error: Option<String>,
    /// When the service accepted the message carrying it.
    pub sent_at: Option<DateTime<Utc>>,
    /// When the event happened.
    pub created_at: DateTime<Utc>,
}

/// One page of a channel's delivery log, newest first.
#[derive(Debug, Clone, Serialize)]
pub struct DeliveryPage {
    /// The deliveries on this page.
    pub deliveries: Vec<StaffChannelDelivery>,
    /// Where the page sits in the whole log.
    pub pagination: Pagination,
}

impl StaffChannels {
    /// Starts building the handle over `pool`.
    ///
    /// `config` decides whether an address may be plain `http` and any host
    /// (outside production only); `credentials` is where each address is
    /// sealed, which must be the database store to add a channel; `roles`
    /// decides which operators hear that a channel was paused.
    #[must_use]
    pub fn builder(
        pool: DbPool,
        config: &AppConfig,
        credentials: &Credentials,
        roles: &RoleSet,
    ) -> Builder {
        Builder {
            pool,
            credentials: credentials.clone(),
            roles: roles.clone(),
            allow_insecure: !config.environment.is_production(),
            events: Events::framework(),
            notification_href: DEFAULT_NOTIFICATION_HREF.to_owned(),
        }
    }

    /// The events a channel may subscribe to.
    #[must_use]
    pub fn events(&self) -> &Events {
        &self.inner.events
    }

    /// Every channel, oldest first.
    ///
    /// # Errors
    /// Answers `500` when the database cannot be read.
    pub async fn list(&self) -> Result<Vec<StaffChannel>, ApiError> {
        let mut connection = self.connection().await?;
        let rows: Vec<ChannelRow> = staff_channels::table
            .order((staff_channels::created_at.asc(), staff_channels::id.asc()))
            .select(ChannelRow::as_select())
            .load(&mut connection)
            .await?;
        Ok(rows.into_iter().map(StaffChannel::from).collect())
    }

    /// One channel.
    ///
    /// # Errors
    /// Answers `404` for a channel that does not exist.
    pub async fn find(&self, channel_id: Uuid) -> Result<StaffChannel, ApiError> {
        let mut connection = self.connection().await?;
        let row: Option<ChannelRow> = staff_channels::table
            .find(channel_id)
            .select(ChannelRow::as_select())
            .first(&mut connection)
            .await
            .optional()?;
        row.map(StaffChannel::from).ok_or_else(ApiError::not_found)
    }

    /// Adds a channel, sealing its address in the credentials store.
    ///
    /// The row, the sealed address, and the audit record commit together.
    ///
    /// # Errors
    /// Answers `400` for a name, an address, or an event the rules refuse,
    /// with the rule in the message, and `409` when this deployment keeps its
    /// credentials in the environment, where an address has nowhere to go.
    pub async fn create(
        &self,
        context: &audit::Context,
        request: NewStaffChannel,
    ) -> Result<StaffChannel, ApiError> {
        let name = valid_name(&request.name)?;
        let destination = self.valid_address(&request.address, request.kind)?;
        let event_types = self.valid_events(&request.event_types)?;
        self.require_store()?;

        let id = Uuid::new_v4();
        let mut connection = self.connection().await?;
        let credentials = &self.inner.credentials;
        let row = connection
            .transaction::<_, ApiError, _>(async |transaction| {
                let row: ChannelRow = diesel::insert_into(staff_channels::table)
                    .values((
                        staff_channels::id.eq(id),
                        staff_channels::name.eq(&name),
                        staff_channels::kind.eq(request.kind),
                        staff_channels::shown_address.eq(hidden_address(&destination)),
                        staff_channels::event_types.eq(&event_types),
                    ))
                    .returning(ChannelRow::as_returning())
                    .get_result(transaction)
                    .await?;
                credentials
                    .set(
                        transaction,
                        context,
                        &credential_name(id),
                        destination.as_str(),
                        None,
                    )
                    .await?;
                audit::record(
                    transaction,
                    context,
                    &audit::Event::new(audit::STAFF_CHANNEL_CREATED, SUBJECT)
                        .subject(id)
                        .label(&name),
                )
                .await?;
                Ok(row)
            })
            .await?;
        self.read_back().await;
        Ok(StaffChannel::from(row))
    }

    /// Renames a channel, changes its events or its address, or pauses or resumes it.
    ///
    /// Resuming clears the reason the framework paused it for. The address
    /// the channel shows, sent back unchanged, keeps the address it has, so a
    /// form that sends every field back is safe.
    ///
    /// # Errors
    /// Answers `404` for a channel that does not exist, and `400` for a name,
    /// an address, or an event the rules refuse.
    pub async fn update(
        &self,
        context: &audit::Context,
        channel_id: Uuid,
        request: StaffChannelUpdate,
    ) -> Result<StaffChannel, ApiError> {
        let name = request.name.as_deref().map(valid_name).transpose()?;
        let event_types = request
            .event_types
            .as_deref()
            .map(|event_types| self.valid_events(event_types))
            .transpose()?;

        let mut connection = self.connection().await?;
        let credentials = &self.inner.credentials;
        let (row, address_changed) = connection
            .transaction::<_, ApiError, _>(async |transaction| {
                let before = lock(transaction, channel_id)
                    .await?
                    .ok_or_else(ApiError::not_found)?;

                let destination = match request.address.as_deref() {
                    Some(address) if !is_shown_address(address, &before.shown_address) => {
                        Some(self.valid_address(address, before.kind)?)
                    }
                    _ => None,
                };
                if destination.is_some() {
                    self.require_store()?;
                }

                let edited = Edited {
                    name: name.unwrap_or_else(|| before.name.clone()),
                    event_types: event_types.unwrap_or_else(|| before.event_types.clone()),
                    active: request.active.unwrap_or(before.active),
                    shown_address: destination
                        .as_ref()
                        .map_or_else(|| before.shown_address.clone(), hidden_address),
                };
                // A reason belongs to a pause the framework made; any change of
                // state by an operator leaves none behind.
                let pause_reason = if edited.active == before.active {
                    before.pause_reason.clone()
                } else {
                    None
                };
                let changes = changes(&before, &edited, destination.is_some());
                if changes.is_empty() {
                    return Ok((before, false));
                }

                let row: ChannelRow = diesel::update(staff_channels::table.find(channel_id))
                    .set((
                        staff_channels::name.eq(&edited.name),
                        staff_channels::event_types.eq(&edited.event_types),
                        staff_channels::active.eq(edited.active),
                        staff_channels::pause_reason.eq(&pause_reason),
                        staff_channels::shown_address.eq(&edited.shown_address),
                        staff_channels::updated_at.eq(diesel::dsl::now),
                    ))
                    .returning(ChannelRow::as_returning())
                    .get_result(transaction)
                    .await?;
                if let Some(destination) = &destination {
                    credentials
                        .set(
                            transaction,
                            context,
                            &credential_name(channel_id),
                            destination.as_str(),
                            None,
                        )
                        .await?;
                }
                audit::record(
                    transaction,
                    context,
                    &audit::Event::new(audit::STAFF_CHANNEL_UPDATED, SUBJECT)
                        .subject(channel_id)
                        .label(&row.name)
                        .changes(changes),
                )
                .await?;
                Ok((row, destination.is_some()))
            })
            .await?;
        if address_changed {
            self.read_back().await;
        }
        Ok(StaffChannel::from(row))
    }

    /// Removes a channel, its delivery log, and its sealed address.
    ///
    /// The address's credential keeps its row, holding no value, as every
    /// cleared credential does.
    ///
    /// # Errors
    /// Answers `404` for a channel that does not exist.
    pub async fn delete(&self, context: &audit::Context, channel_id: Uuid) -> Result<(), ApiError> {
        let mut connection = self.connection().await?;
        let credentials = &self.inner.credentials;
        connection
            .transaction::<_, ApiError, _>(async |transaction| {
                let name: String = diesel::delete(staff_channels::table.find(channel_id))
                    .returning(staff_channels::name)
                    .get_result(transaction)
                    .await
                    .optional()?
                    .ok_or_else(ApiError::not_found)?;
                if credentials.is_stored() {
                    credentials
                        .clear(transaction, context, &credential_name(channel_id))
                        .await?;
                }
                audit::record(
                    transaction,
                    context,
                    &audit::Event::new(audit::STAFF_CHANNEL_DESTROYED, SUBJECT)
                        .subject(channel_id)
                        .label(&name),
                )
                .await?;
                Ok(())
            })
            .await
    }

    /// Queues a test message to one channel, whatever it subscribes to and paused or not.
    ///
    /// It is an ordinary delivery of [`TEST_EVENT`], so it proves the whole
    /// path (the address, the pacing, the service's answer) and reads in the
    /// delivery log like any other.
    ///
    /// # Errors
    /// Answers `404` for a channel that does not exist.
    pub async fn send_test(&self, channel_id: Uuid) -> Result<StaffChannelDelivery, ApiError> {
        let mut connection = self.connection().await?;
        let row = connection
            .transaction::<_, ApiError, _>(async |transaction| {
                lock(transaction, channel_id)
                    .await?
                    .ok_or_else(ApiError::not_found)?;
                let row: DeliveryRow = diesel::insert_into(staff_channel_deliveries::table)
                    .values((
                        staff_channel_deliveries::staff_channel_id.eq(channel_id),
                        staff_channel_deliveries::event_type.eq(TEST_EVENT),
                        staff_channel_deliveries::payload.eq(json!({})),
                    ))
                    .returning(DeliveryRow::as_returning())
                    .get_result(transaction)
                    .await?;
                jobs::enqueue_query(transaction, &DeliverStaffChannel::nudge(channel_id)).await?;
                Ok(row)
            })
            .await?;
        Ok(self.view(row))
    }

    /// One page of a channel's delivery log, newest first.
    ///
    /// # Errors
    /// Answers `404` for a channel that does not exist.
    pub async fn deliveries(
        &self,
        channel_id: Uuid,
        params: &ListParams,
    ) -> Result<DeliveryPage, ApiError> {
        let mut connection = self.connection().await?;
        let exists: bool =
            diesel::select(diesel::dsl::exists(staff_channels::table.find(channel_id)))
                .get_result(&mut connection)
                .await?;
        if !exists {
            return Err(ApiError::not_found());
        }

        let total: i64 = staff_channel_deliveries::table
            .filter(staff_channel_deliveries::staff_channel_id.eq(channel_id))
            .count()
            .get_result(&mut connection)
            .await?;
        let rows: Vec<DeliveryRow> = staff_channel_deliveries::table
            .filter(staff_channel_deliveries::staff_channel_id.eq(channel_id))
            .order((
                staff_channel_deliveries::created_at.desc(),
                staff_channel_deliveries::id.desc(),
            ))
            .limit(params.limit())
            .offset(params.offset())
            .select(DeliveryRow::as_select())
            .load(&mut connection)
            .await?;

        Ok(DeliveryPage {
            deliveries: rows.into_iter().map(|row| self.view(row)).collect(),
            pagination: Pagination::new(params, total),
        })
    }

    /// A delivery as the log shows it: its label, and its message's title redacted.
    ///
    /// A renderer that panics reads as its event's label, so one broken
    /// renderer never breaks the log that shows what it lost.
    fn view(&self, row: DeliveryRow) -> StaffChannelDelivery {
        let events = &self.inner.events;
        let label = events.label(&row.event_type).to_owned();
        let rendered = catch_unwind(AssertUnwindSafe(|| {
            events
                .render(&row.event_type, &row.payload)
                .title()
                .to_owned()
        }));
        let title = redact(rendered.as_deref().unwrap_or(&label));
        StaffChannelDelivery {
            label,
            title,
            id: row.id,
            event_type: row.event_type,
            status: row.status,
            attempts: row.attempts,
            response_status: row.response_status,
            last_error: row.last_error,
            sent_at: row.sent_at,
            created_at: row.created_at,
        }
    }

    /// Holds `address` to the rules a `kind` channel's address must meet here.
    fn valid_address(&self, address: &str, kind: Kind) -> Result<Url, ApiError> {
        validate_destination(address, kind.format(), self.inner.allow_insecure)
            .map_err(ApiError::validation)
    }

    /// Holds `event_types` to the registry, answering them deduplicated in its order.
    fn valid_events(&self, event_types: &[String]) -> Result<Vec<String>, ApiError> {
        let events = &self.inner.events;
        let unknown: Vec<&str> = event_types
            .iter()
            .map(|event_type| event_type.trim())
            .filter(|event_type| !events.is_event_type(event_type))
            .collect();
        if !unknown.is_empty() {
            return Err(ApiError::validation(format!(
                "A staff channel cannot receive {}.",
                unknown.join(", ")
            )));
        }
        Ok(events
            .iter()
            .map(EventType::event_type)
            .filter(|declared| event_types.iter().any(|chosen| chosen.trim() == *declared))
            .map(str::to_owned)
            .collect())
    }

    /// Refuses a write that would seal an address where none can be sealed.
    fn require_store(&self) -> Result<(), ApiError> {
        if self.inner.credentials.is_stored() {
            return Ok(());
        }
        Err(ApiError::conflict(
            "This deployment keeps its credentials in the environment, so a staff channel's \
             address has nowhere to be sealed.",
        ))
    }

    /// Reads the store again, so this process posts with an address it just stored.
    ///
    /// The address is stored by then, so a read that fails is logged rather
    /// than answered as a failed save; delivery reads the store again itself.
    async fn read_back(&self) {
        if let Err(error) = self.inner.credentials.refresh().await {
            tracing::warn!(
                error.message = %error,
                "a staff channel's address was stored and could not be read back: \
                 {{error.message}}",
            );
        }
    }

    async fn connection(
        &self,
    ) -> Result<
        diesel_async::pooled_connection::deadpool::Object<diesel_async::AsyncPgConnection>,
        ApiError,
    > {
        self.inner.pool.get().await.map_err(|error| {
            tracing::error!(
                error.message = %error,
                "the staff channels could not reach the database: {{error.message}}",
            );
            ApiError::internal()
        })
    }
}

/// What an update leaves a channel as.
struct Edited {
    name: String,
    event_types: Vec<String>,
    active: bool,
    /// The address as it is shown, which is all the audit log ever names of it.
    shown_address: String,
}

/// The audit change set from `before` to `after`, naming only what moved.
///
/// A replaced address is named even when it shows the same as the one it
/// replaced: a new token for the same channel, or a changed query, hides the
/// same way, and is still a new address.
fn changes(before: &ChannelRow, after: &Edited, address_replaced: bool) -> audit::Changes {
    let mut changes = audit::Changes::new();
    if after.name != before.name {
        changes = changes.field("name", before.name.as_str(), after.name.as_str());
    }
    if after.event_types != before.event_types {
        changes = changes.field(
            "event_types",
            json!(before.event_types),
            json!(after.event_types),
        );
    }
    if after.active != before.active {
        changes = changes.field("active", before.active, after.active);
    }
    if address_replaced || after.shown_address != before.shown_address {
        changes = changes.field(
            "address",
            before.shown_address.as_str(),
            after.shown_address.as_str(),
        );
    }
    changes
}

/// A channel's name, trimmed, or the rule it broke.
fn valid_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
        return Err(ApiError::validation(format!(
            "Name the channel in 1 to {MAX_NAME_LENGTH} characters."
        )));
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[test]
    fn a_name_is_trimmed_and_held_to_its_length() {
        assert_eq!(valid_name("  Critical  ").ok().as_deref(), Some("Critical"));
        valid_name("   ").expect_err("a blank name is refused");
        valid_name(&"x".repeat(101)).expect_err("a long name is refused");
        valid_name(&"é".repeat(100)).expect("a name is counted in characters");
    }
}
