//! One staff channel: where it is, what it receives, and whether it is live.
//!
//! The row keeps the channel's name, its service, the events it subscribes
//! to, and its address as it is shown, with the token segment hidden. The
//! address itself is a credential (anyone holding it can post to the
//! channel), so it lives in the credentials store, sealed under
//! [`credential_name`], and only the delivery reads it back.

use std::fmt::{self, Display, Formatter};
use std::io::Write as _;

use chrono::{DateTime, TimeDelta, Utc};
use diesel::deserialize::{self, FromSql, FromSqlRow};
use diesel::expression::AsExpression;
use diesel::pg::{Pg, PgValue};
use diesel::prelude::*;
use diesel::serialize::{self, Output, ToSql};
use diesel::sql_types::Text;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::schema::staff_channels;
use crate::webhooks::Format;

/// The chat service a channel is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, AsExpression, FromSqlRow)]
#[diesel(sql_type = Text)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A Slack incoming webhook, sent Block Kit.
    Slack,
    /// A Discord webhook, sent one embed.
    Discord,
}

impl Kind {
    /// The value's spelling in the database and in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slack => "slack",
            Self::Discord => "discord",
        }
    }

    /// The webhook format whose address rules and rendering this service shares.
    pub(crate) const fn format(self) -> Format {
        match self {
            Self::Slack => Format::Slack,
            Self::Discord => Format::Discord,
        }
    }

    /// The least time between two messages to one channel of this service.
    ///
    /// Slack documents one message per second per channel for an incoming
    /// webhook, with short bursts tolerated; Discord reports its own buckets in
    /// each answer's `X-RateLimit-*` headers, which delivery honours on top of
    /// this, so one second is a floor that keeps a Discord channel from
    /// spending its bucket at once. Either service's `429` and `Retry-After`
    /// still win over both.
    pub(crate) fn spacing(self) -> TimeDelta {
        match self {
            Self::Slack | Self::Discord => TimeDelta::seconds(1),
        }
    }
}

impl Display for Kind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ToSql<Text, Pg> for Kind {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Pg>) -> serialize::Result {
        out.write_all(self.as_str().as_bytes())?;
        Ok(serialize::IsNull::No)
    }
}

impl FromSql<Text, Pg> for Kind {
    fn from_sql(bytes: PgValue<'_>) -> deserialize::Result<Self> {
        // A `CHECK` constraint keeps any other value out of the column, so an
        // unknown one is a corrupted row, never a service to guess at.
        match bytes.as_bytes() {
            b"slack" => Ok(Self::Slack),
            b"discord" => Ok(Self::Discord),
            other => Err(format!(
                "unknown staff channel kind {:?}",
                String::from_utf8_lossy(other)
            )
            .into()),
        }
    }
}

/// The name a channel's address is sealed under in the credentials store.
///
/// Spelled like every credential name (`STAFF_CHANNEL_` and the id's 32 hex
/// digits), and declared by nobody: the feature owns it, so the operator
/// credentials screen never lists it and the store tells nobody about it.
#[must_use]
pub fn credential_name(channel_id: Uuid) -> String {
    format!(
        "STAFF_CHANNEL_{}",
        channel_id.simple().to_string().to_ascii_uppercase()
    )
}

/// One staff channel, as its row holds it.
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = staff_channels)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub(super) struct ChannelRow {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) kind: Kind,
    pub(super) shown_address: String,
    pub(super) event_types: Vec<String>,
    pub(super) active: bool,
    pub(super) pause_reason: Option<String>,
    pub(super) next_send_at: Option<DateTime<Utc>>,
    pub(super) run_id: Option<Uuid>,
    pub(super) run_due_at: Option<DateTime<Utc>>,
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
}

/// A staff channel as an operator sees it. Its address shows with the token hidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaffChannel {
    /// The channel's id.
    pub id: Uuid,
    /// What operators call it, such as "Critical" or "General".
    pub name: String,
    /// The service it is on.
    pub kind: Kind,
    /// Its address, with the last path segment (the token) replaced by `…`.
    pub address: String,
    /// The event types it receives, in the order the registry lists them.
    pub event_types: Vec<String>,
    /// Whether it receives new events.
    pub active: bool,
    /// Why the framework paused it, while it is paused for a reason.
    pub pause_reason: Option<String>,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// When an operator last changed it.
    pub updated_at: DateTime<Utc>,
}

impl From<ChannelRow> for StaffChannel {
    fn from(row: ChannelRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            kind: row.kind,
            address: row.shown_address,
            event_types: row.event_types,
            active: row.active,
            pause_reason: row.pause_reason,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{Kind, credential_name};
    use crate::credentials::is_name;
    use crate::webhooks::Format;

    #[test]
    fn the_address_is_sealed_under_a_credential_name_of_its_own() {
        let id = Uuid::new_v4();
        let name = credential_name(id);

        assert!(is_name(&name), "{name} must be a valid credential name");
        assert!(name.ends_with(&id.simple().to_string().to_ascii_uppercase()));
        assert_ne!(name, credential_name(Uuid::new_v4()));
    }

    #[test]
    fn each_kind_shares_its_webhook_format() {
        assert_eq!(Kind::Slack.format(), Format::Slack);
        assert_eq!(Kind::Discord.format(), Format::Discord);
        assert_eq!(Kind::Discord.to_string(), "discord");
    }
}
