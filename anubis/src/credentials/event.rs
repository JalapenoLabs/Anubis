//! What happened to a credential, for whoever relays it beyond the application.
//!
//! The store tells operators itself, through the audit log and their
//! notifications. An [`Event`] is the same news for somewhere else: the staff
//! channels an application posts to, a pager. A [`Relay`] the application
//! hands [`super::Builder::relay`] receives each one on the connection that
//! made it, inside its transaction, so whatever it queues commits with the
//! change it describes and a rolled-back change relays nothing. No event ever
//! carries a value.

use std::pin::Pin;

use chrono::{DateTime, Utc};
use diesel::QueryResult;
use diesel_async::AsyncPgConnection;
use serde::Serialize;

/// One thing that happened to a credential. Never carries its value.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// The value was set, replaced, or cleared, or its expiry changed.
    Changed {
        /// The credential's name, e.g. `STRIPE_SECRET_KEY`.
        name: String,
        /// What the settings screen calls it.
        label: String,
        /// What happened to it.
        change: Change,
        /// Who did it, by the name copied at the time; `None` for the system.
        by: Option<String>,
    },
    /// The expiry is near: sent 14, 7, and 1 days before it, once each.
    Expiring {
        /// The credential's name.
        name: String,
        /// What the settings screen calls it.
        label: String,
        /// When the provider stops accepting it.
        expires_at: DateTime<Utc>,
        /// Whole days left, rounded up, so `1` is the last day.
        days_left: i64,
    },
    /// The provider refused it for the first time since it last worked.
    Failed {
        /// The credential's name.
        name: String,
        /// What the settings screen calls it.
        label: String,
        /// The provider's words.
        refusal: String,
    },
}

impl Event {
    /// The event's type, as staff channels subscribe to it.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Changed { .. } => CHANGED,
            Self::Expiring { .. } => EXPIRING,
            Self::Failed { .. } => FAILED,
        }
    }

    /// The credential the event is about.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Changed { name, .. }
            | Self::Expiring { name, .. }
            | Self::Failed { name, .. } => name,
        }
    }
}

/// A value was set, replaced, or cleared, or an expiry changed.
pub const CHANGED: &str = "credential.changed";

/// An expiry is 14, 7, or 1 days away.
pub const EXPIRING: &str = "credential.expiring";

/// A provider refused a credential that used to work, or never had.
pub const FAILED: &str = "credential.failed";

/// What a [`Event::Changed`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// A value was stored where there was none.
    Set,
    /// A value replaced another.
    Replaced,
    /// Only the expiry moved.
    ExpiryChanged,
    /// The value was cleared.
    Cleared,
}

/// What a [`Relay`] returns.
pub type RelayFuture<'a> = Pin<Box<dyn Future<Output = QueryResult<()>> + Send + 'a>>;

/// Hands a credential's [`Event`]s on, inside the transaction that caused them.
///
/// Queue what has to happen on `connection` (a job, a row) rather than doing
/// it: the transaction may still roll back, and a message already posted
/// cannot be. An error rolls the change back with it, so return one only when
/// the change must not happen without its relay.
pub trait Relay: Send + Sync + 'static {
    /// Hands `event` on.
    fn relay<'a>(
        &'a self,
        connection: &'a mut AsyncPgConnection,
        event: &'a Event,
    ) -> RelayFuture<'a>;
}
