//! Staff channels: the deployment's events in its operators' own Slack and Discord channels.
//!
//! An operator adds any number of channels, each a Slack incoming webhook or
//! a Discord webhook, and each chooses its own events from none: a team might
//! keep one channel for errors and refused credentials and another for
//! sign-ups and releases. Nothing is preset, so a deployment that adds no
//! channel posts nothing. The full design is in `docs/staff-channels.md`.
//!
//! # Events
//!
//! [`Events`] is the registry: the framework's own events (a sign-up, a new
//! organization, an error report filed or recurring, a credential changed,
//! expiring, or refused, a release going live, and a user report) and the
//! application's, each declared with an [`EventType`](crate::webhooks::EventType)
//! (a label, a description for the settings screen, and a renderer to one
//! [`ChatMessage`](crate::chat::ChatMessage)), the same declaration outgoing
//! webhooks use, so one renderer serves both.
//!
//! [`emit`] is the producer surface, and it is `webhooks::emit`'s sibling: it
//! writes a delivery per subscribed channel and queues their delivery on the
//! caller's connection, so an event commits with the write that caused it and
//! a rolled-back write posts nothing.
//!
//! ```ignore
//! anubis::staff_channels::emit(connection, "server.created", &json!({ "name": name })).await?;
//! ```
//!
//! # Delivery
//!
//! [`DeliverStaffChannel`] on its own `staff_channels` queue posts what one
//! channel has waiting, one message per run, and runs one at a time per
//! channel. Each channel is held to its service's rate limit (Slack's one
//! message a second, Discord's buckets, and either's `429`), and a burst of
//! one kind of event is folded: the first goes at once, and everything of that
//! kind within the minute after it arrives as one summary ("Sign-up: 12 more
//! in the last minute"). Every message is passed through
//! [`crate::reporting::redact`] before it leaves. A channel whose service
//! refuses its address, or that keeps failing, is paused and its operators are
//! told.
//!
//! # The address
//!
//! A channel's address is itself a credential, so it is sealed in the
//! [credentials store](crate::credentials) under a name the feature owns
//! ([`credential_name`]) and shown with its token hidden. Every use is
//! recorded against it, as GitHub's answers are against the error report
//! token.

mod channel;
mod channels;
mod delivery;
mod events;
mod relay;
mod release;
mod routes;

use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde::Serialize;
use serde_json::Value as JsonValue;
use uuid::Uuid;

#[doc(inline)]
pub use channel::{Kind, StaffChannel, credential_name};
#[doc(inline)]
pub use channels::{
    Builder, DeliveryPage, NewStaffChannel, StaffChannelDelivery, StaffChannelUpdate, StaffChannels,
};
#[doc(inline)]
pub use delivery::{DeliverStaffChannel, DeliveryStatus, QUEUE};
#[doc(inline)]
pub use events::{
    ACCOUNT_SIGNED_UP, CREDENTIAL_CHANGED, CREDENTIAL_EXPIRING, CREDENTIAL_FAILED,
    ERROR_REPORT_FILED, ERROR_REPORT_RECURRING, Events, ORGANIZATION_CREATED, RELEASE_LIVE,
    TEST_EVENT, USER_REPORT_SUBMITTED,
};
#[doc(inline)]
pub use relay::CredentialRelay;
#[doc(inline)]
pub use release::announce_release;
#[doc(inline)]
pub use routes::router;

use crate::jobs;
use crate::reporting::{is_secret_name, redact};
use crate::schema::{staff_channel_deliveries, staff_channels};

/// The permission subject operators are granted to read and manage staff channels.
///
/// Named only by platform roles, like `Platform::Credential`, so it never
/// enters an organization's role vocabulary:
///
/// ```yaml
/// operator:
///   scopes: [platform]
///   models:
///     Platform::StaffChannel: [manage]
/// ```
pub const SUBJECT: &str = "Platform::StaffChannel";

/// What a value under a secret-named key reads as once masked, as `redact` writes it.
const SECRET_MASK: &str = "[redacted]";

/// Where an operator's notice about a paused channel leads by default.
///
/// The starter's staff channels screen. An application serving it elsewhere
/// names its own with [`Builder::notification_href`].
pub const DEFAULT_NOTIFICATION_HREF: &str = "/operator/staff-channels";

/// Posts `event_type` to every live channel that subscribes to it, once the caller commits.
///
/// Writes one `pending` delivery per channel and queues one
/// [`DeliverStaffChannel`] per channel, all through `connection`, so calling
/// this inside the transaction that wrote what the event is about ties the
/// two together. The payload is redacted before it is stored: every string in
/// it passes through [`redact`], so the delivery log never holds what the
/// message could not carry. Answers how many channels it reached; a
/// deployment with no channel subscribed costs one query and reaches none.
///
/// # Errors
/// Returns the underlying query error, rather than an error type of its own,
/// because the caller is already inside a Diesel transaction and the failure
/// belongs in its rollback. A payload that will not serialize surfaces as
/// [`SerializationError`](diesel::result::Error::SerializationError).
pub async fn emit(
    connection: &mut AsyncPgConnection,
    event_type: &str,
    payload: &impl Serialize,
) -> QueryResult<usize> {
    let payload = serde_json::to_value(payload)
        .map_err(|source| diesel::result::Error::SerializationError(Box::new(source)))?;
    emit_value(connection, event_type, redacted(payload)).await
}

/// [`emit`] once the payload is JSON, so the body compiles once for every payload type.
async fn emit_value(
    connection: &mut AsyncPgConnection,
    event_type: &str,
    payload: JsonValue,
) -> QueryResult<usize> {
    let channel_ids: Vec<Uuid> = staff_channels::table
        .filter(staff_channels::active.eq(true))
        .filter(staff_channels::event_types.contains(vec![event_type]))
        .order(staff_channels::id.asc())
        .select(staff_channels::id)
        .load(connection)
        .await?;
    if channel_ids.is_empty() {
        return Ok(0);
    }

    let deliveries: Vec<_> = channel_ids
        .iter()
        .map(|channel_id| {
            (
                staff_channel_deliveries::staff_channel_id.eq(*channel_id),
                staff_channel_deliveries::event_type.eq(event_type),
                staff_channel_deliveries::payload.eq(&payload),
            )
        })
        .collect();
    diesel::insert_into(staff_channel_deliveries::table)
        .values(&deliveries)
        .execute(connection)
        .await?;

    for channel_id in &channel_ids {
        jobs::enqueue_query(connection, &DeliverStaffChannel::nudge(*channel_id)).await?;
    }
    Ok(channel_ids.len())
}

/// `value` with every string in it, at any depth, passed through [`redact`].
///
/// Text is masked by shape, and a value under a secret-named key
/// (`password`, `token`, `api_key`) is masked whatever it looks like, since
/// in structured data the name sits apart from the value it describes. Keys
/// themselves are left alone: they are the payload's shape, written by code.
fn redacted(value: JsonValue) -> JsonValue {
    match value {
        JsonValue::String(text) => JsonValue::String(redact(&text)),
        JsonValue::Array(items) => JsonValue::Array(items.into_iter().map(redacted).collect()),
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .into_iter()
                .map(|(key, value)| {
                    let masked = if is_secret_name(&key) && !value.is_null() {
                        JsonValue::String(SECRET_MASK.to_owned())
                    } else {
                        redacted(value)
                    };
                    (key, masked)
                })
                .collect(),
        ),
        other @ (JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number(_)) => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::redacted;

    #[test]
    fn a_payload_is_redacted_at_every_depth_before_it_is_stored() {
        let payload = json!({
            "name": "ada@example.com",
            "nested": { "note": "Authorization: Bearer abcdefghijklmnop", "password": "plain" },
            "list": ["token=hunter2", 3, true, null],
            "API_KEY": 123_456,
            "session": null,
        });

        let masked = redacted(payload).to_string();

        for secret in [
            "ada@example.com",
            "abcdefghijklmnop",
            "hunter2",
            "plain",
            "123456",
        ] {
            assert!(!masked.contains(secret), "{secret} leaked into {masked}");
        }
        assert!(masked.contains(r#""password":"[redacted]""#), "{masked}");
        assert!(
            masked.contains(r#""session":null"#),
            "nothing to mask: {masked}"
        );
        assert!(
            masked.contains(r#""list":["token=[redacted]",3,true,null]"#),
            "{masked}"
        );
    }
}
