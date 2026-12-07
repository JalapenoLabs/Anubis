//! Webhook endpoints: what a team subscribed, and the credential it delivers with.
//!
//! An endpoint is one team's standing request to be told about events. It
//! carries where to send them, the event types it wants, the [`Format`] each
//! delivery takes, whether it is live, optionally the one [`Resource`] it is
//! about, and the sealed credential a delivery needs.
//!
//! The credential is **encrypted**, not hashed, which is the one place the
//! framework's token discipline does not apply. What it holds depends on the
//! format:
//!
//! - a [`Format::Json`] endpoint keeps its **signing secret**, because signing
//!   a request body means recomputing an HMAC over it at send time, which a
//!   one-way hash cannot do;
//! - a [`Format::Discord`] or [`Format::Slack`] endpoint keeps its whole
//!   **address**, because a chat webhook's address is itself the credential:
//!   anyone holding it can post to the channel. Its `url` shows the address
//!   with its secret last segment hidden.
//!
//! Either way it is sealed with [`crate::auth::secret_box`] under
//! `ANUBIS_SECRET_KEY`: a stolen database yields nothing without the key, and a
//! signing secret is shown to the team exactly once, when the endpoint is
//! created.

use std::fmt::{self, Display, Formatter};
use std::io::Write as _;

use chrono::{DateTime, Utc};
use diesel::deserialize::{self, FromSql, FromSqlRow};
use diesel::expression::AsExpression;
use diesel::pg::{Pg, PgValue};
use diesel::prelude::*;
use diesel::serialize::{self, Output, ToSql};
use diesel::sql_types::Text;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::auth::secret_box::{self, SecretKey};
use crate::schema::webhook_endpoints;

/// Prefixes every generated signing secret.
///
/// Purely a courtesy to whoever finds one in a log or a config file: the
/// prefix says what the value is and where it came from. It is part of the
/// secret and is signed over like the rest of it.
const SECRET_PREFIX: &str = "whsec_";

/// Stands in for the hidden last segment of a chat endpoint's address.
const HIDDEN_SEGMENT: &str = "…";

/// What a delivery's body is, and how it is sent.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, AsExpression, FromSqlRow,
)]
#[diesel(sql_type = Text)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// The event's payload as JSON, signed with the endpoint's secret.
    #[default]
    Json,
    /// A Discord channel message: one embed, posted unsigned.
    Discord,
    /// A Slack channel message in Block Kit, posted unsigned.
    Slack,
}

impl Format {
    /// The value's spelling in the database and in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Discord => "discord",
            Self::Slack => "slack",
        }
    }

    /// Whether deliveries are signed, which only a JSON receiver can verify.
    #[must_use]
    pub const fn is_signed(self) -> bool {
        matches!(self, Self::Json)
    }
}

impl Display for Format {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ToSql<Text, Pg> for Format {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Pg>) -> serialize::Result {
        out.write_all(self.as_str().as_bytes())?;
        Ok(serialize::IsNull::No)
    }
}

impl FromSql<Text, Pg> for Format {
    fn from_sql(bytes: PgValue<'_>) -> deserialize::Result<Self> {
        // A `CHECK` constraint keeps any other value out of the column, so an
        // unknown one is a corrupted row. Reading it as JSON would sign and
        // send a chat endpoint's sealed address as if it were a secret.
        match bytes.as_bytes() {
            b"json" => Ok(Self::Json),
            b"discord" => Ok(Self::Discord),
            b"slack" => Ok(Self::Slack),
            other => Err(format!(
                "unknown webhook format {:?}",
                String::from_utf8_lossy(other)
            )
            .into()),
        }
    }
}

/// One of the application's records, which an event can be about.
///
/// The kind is spelled the way a resource grant spells it (`Server`,
/// `server`, `BackupJob`): a letter, then letters, digits, and underscores, up
/// to 64 characters. The framework never looks the record up; the kind and the
/// id only have to match what the application emits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Resource {
    /// What sort of record it is.
    pub kind: String,
    /// Which one.
    pub id: Uuid,
}

impl Resource {
    /// The record of `kind` whose id is `id`.
    ///
    /// # Panics
    /// Panics when `kind` is not a letter followed by up to 63 letters,
    /// digits, or underscores. A kind is the application's own constant, so a
    /// malformed one is a programming mistake; use [`Resource::parse`] for a
    /// kind that arrived in a request.
    #[must_use]
    pub fn new(kind: impl Into<String>, id: Uuid) -> Self {
        let kind = kind.into();
        assert!(
            is_resource_kind(&kind),
            "resource kind {kind:?} must be a letter then letters, digits, or underscores",
        );
        Self { kind, id }
    }

    /// The record of `kind` whose id is `id`, or `None` when the kind is malformed.
    #[must_use]
    pub fn parse(kind: &str, id: Uuid) -> Option<Self> {
        is_resource_kind(kind).then(|| Self {
            kind: kind.to_owned(),
            id,
        })
    }
}

/// Returns `true` when `kind` is shaped the way the table's check allows.
fn is_resource_kind(kind: &str) -> bool {
    let mut characters = kind.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && kind.len() <= 64
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// A team's subscription to a set of event types.
///
/// The sealed credential is deliberately absent: this struct is what every
/// endpoint of the management API serializes, and a signing secret leaves the
/// server exactly once, in the create response.
#[derive(Debug, Clone, Serialize, Queryable, Selectable)]
#[diesel(table_name = webhook_endpoints)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct WebhookEndpoint {
    /// Primary key, and the id deliveries hang off.
    pub id: Uuid,
    /// The team that owns the subscription and sees its deliveries.
    pub team_id: Uuid,
    /// Where deliveries go. For a Discord or Slack endpoint, the address with
    /// its secret last segment hidden; the whole address is sealed.
    pub url: String,
    /// What the team called this subscription.
    pub description: Option<String>,
    /// The event types this endpoint receives. An empty list receives nothing.
    pub event_types: Vec<String>,
    /// A paused endpoint keeps its history and receives nothing new.
    pub active: bool,
    /// What each delivery's body is. Fixed when the endpoint is created.
    pub format: Format,
    /// The kind of the one record this endpoint hears about, or `None` for
    /// every event of its team. Fixed when the endpoint is created.
    pub resource_kind: Option<String>,
    /// The id of that record, set exactly when `resource_kind` is.
    pub resource_id: Option<Uuid>,
    /// When the endpoint was created.
    pub created_at: DateTime<Utc>,
    /// When the endpoint was last updated.
    pub updated_at: DateTime<Utc>,
}

impl WebhookEndpoint {
    /// The record this endpoint is filtered to, when it is filtered.
    #[must_use]
    pub fn resource(&self) -> Option<Resource> {
        match (&self.resource_kind, self.resource_id) {
            (Some(kind), Some(id)) => Some(Resource {
                kind: kind.clone(),
                id,
            }),
            _ => None,
        }
    }
}

#[derive(Insertable)]
#[diesel(table_name = webhook_endpoints)]
struct NewWebhookEndpoint<'a> {
    team_id: Uuid,
    url: &'a str,
    description: Option<&'a str>,
    event_types: &'a [String],
    secret: &'a str,
    format: Format,
    resource_kind: Option<&'a str>,
    resource_id: Option<Uuid>,
}

/// The fields an update may change, each absent meaning "leave it alone".
///
/// The format and the resource filter are not among them: each decides what
/// the endpoint is, and the application's gate admitted the endpoint as it
/// was created.
#[expect(
    clippy::option_option,
    reason = "Diesel's changeset shape for a nullable column"
)]
#[derive(Debug, Default, AsChangeset)]
#[diesel(table_name = webhook_endpoints)]
pub(super) struct WebhookEndpointChanges {
    pub url: Option<String>,
    pub secret: Option<String>,
    pub description: Option<Option<String>>,
    pub event_types: Option<Vec<String>>,
    pub active: Option<bool>,
}

impl WebhookEndpointChanges {
    /// Returns `true` when nothing was submitted, which Diesel refuses to
    /// update.
    pub(super) fn is_empty(&self) -> bool {
        self.url.is_none()
            && self.secret.is_none()
            && self.description.is_none()
            && self.event_types.is_none()
            && self.active.is_none()
    }
}

/// An endpoint about to be created, already validated.
pub(super) struct Creation<'a> {
    pub team_id: Uuid,
    pub destination: &'a Url,
    pub format: Format,
    pub resource: Option<&'a Resource>,
    pub description: Option<&'a str>,
    pub event_types: &'a [String],
}

/// Creates an endpoint and seals its credential.
///
/// Returns the endpoint, and for a JSON endpoint the raw signing secret it was
/// minted with; the secret is not recoverable afterwards, because only its
/// sealed form is stored. A chat endpoint's credential is the address the team
/// already holds, so nothing is returned for it.
///
/// # Errors
/// Returns the underlying query error when the insert fails.
pub(super) async fn create(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
    creation: Creation<'_>,
) -> QueryResult<(WebhookEndpoint, Option<String>)> {
    let (shown_url, credential, raw_secret) = if creation.format.is_signed() {
        let raw_secret = format!("{SECRET_PREFIX}{}", crate::auth::token::generate());
        (
            creation.destination.to_string(),
            raw_secret.clone(),
            Some(raw_secret),
        )
    } else {
        (
            hidden_address(creation.destination),
            creation.destination.to_string(),
            None,
        )
    };
    let sealed = secret_box::encrypt(key, &credential);

    let endpoint = diesel::insert_into(webhook_endpoints::table)
        .values(NewWebhookEndpoint {
            team_id: creation.team_id,
            url: &shown_url,
            description: creation.description,
            event_types: creation.event_types,
            secret: &sealed,
            format: creation.format,
            resource_kind: creation.resource.map(|resource| resource.kind.as_str()),
            resource_id: creation.resource.map(|resource| resource.id),
        })
        .returning(WebhookEndpoint::as_returning())
        .get_result(connection)
        .await?;

    Ok((endpoint, raw_secret))
}

/// The columns a new destination writes for an endpoint of `format`.
///
/// A JSON endpoint shows its address and keeps its signing secret, so only
/// `url` moves. A chat endpoint's address is its credential, so the address is
/// sealed again and `url` shows it hidden.
pub(super) fn destination_changes(
    key: &SecretKey,
    format: Format,
    destination: &Url,
) -> (String, Option<String>) {
    if format.is_signed() {
        return (destination.to_string(), None);
    }

    (
        hidden_address(destination),
        Some(secret_box::encrypt(key, destination.as_str())),
    )
}

/// Applies a submitted change to one endpoint, returning it as it now stands.
///
/// # Errors
/// Returns the underlying query error when the update fails.
pub(super) async fn update(
    connection: &mut AsyncPgConnection,
    endpoint: WebhookEndpoint,
    changes: WebhookEndpointChanges,
) -> QueryResult<WebhookEndpoint> {
    if changes.is_empty() {
        return Ok(endpoint);
    }

    diesel::update(webhook_endpoints::table.find(endpoint.id))
        .set(changes)
        .returning(WebhookEndpoint::as_returning())
        .get_result(connection)
        .await
}

/// Opens one endpoint's sealed credential.
///
/// # Errors
/// Returns the underlying query error when the lookup fails. A credential that
/// no longer decrypts, because `ANUBIS_SECRET_KEY` rotated, comes back as
/// `None`: nothing can be sent to that endpoint until it is recreated, which
/// is safer than sending an unsigned or wrongly signed request.
pub(super) async fn credential(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
    endpoint_id: Uuid,
) -> QueryResult<Option<String>> {
    let sealed: Option<String> = webhook_endpoints::table
        .find(endpoint_id)
        .select(webhook_endpoints::secret)
        .first(connection)
        .await
        .optional()?;

    Ok(
        sealed.and_then(|sealed| match secret_box::decrypt(key, &sealed) {
            Ok(credential) => Some(credential),
            Err(error) => {
                tracing::error!(
                    webhook.endpoint.id = %endpoint_id,
                    error.message = %error,
                    "the endpoint's credential could not be opened: {{error.message}}",
                );
                None
            }
        }),
    )
}

/// Rejects a URL an endpoint may not point at.
///
/// Deliveries are requests this server makes on a user's instruction, which is
/// server-side request forgery by construction. Two rules bound it:
///
/// 1. **HTTPS only**, so a payload is not readable in transit. Plain `http://`
///    is accepted outside production only, because a developer testing
///    against `localhost` has no certificate and no attacker.
/// 2. **No credentials in the URL**, which would otherwise be sent to whatever
///    the host resolves to.
///
/// What this does **not** do is stop a hostname that resolves to a private
/// address, or one that resolves differently on the second lookup than on the
/// first (DNS rebinding). Closing that needs resolution and connection to
/// happen under one policy, which is on the roadmap; `docs/webhooks.md` states
/// the posture.
///
/// # Errors
/// Returns a user-safe message naming the rule the URL broke.
pub(super) fn validate_url(url: &str, allow_insecure: bool) -> Result<Url, &'static str> {
    let parsed = Url::parse(url.trim()).map_err(|_error| "Enter a valid URL.")?;

    match parsed.scheme() {
        "https" => {}
        "http" if allow_insecure => {}
        "http" => return Err("Webhook endpoints must use https in production."),
        _ => return Err("Webhook endpoints must use https."),
    }

    if parsed.host_str().is_none() {
        return Err("Enter a URL with a host name.");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Leave credentials out of the webhook URL.");
    }

    Ok(parsed)
}

/// Rejects a destination an endpoint of `format` may not deliver to.
///
/// Everything [`validate_url`] checks, and for a chat format two more rules:
///
/// - **Not a shown address.** A chat address whose last segment is the hidden
///   marker is the form [`hidden_address`] shows, and sealing it would replace
///   the endpoint's real credential with a placeholder.
/// - **In production, the service's own shape.** A Discord endpoint must be
///   `https://discord.com/api[/v<n>]/webhooks/<id>/<token>` (or the
///   `discordapp.com`, `ptb`, or `canary` hosts) and a Slack endpoint
///   `https://hooks.slack.com/services/<team>/<bot>/<token>`, exactly. An
///   unsigned message to any other host is a webhook nobody can verify, a
///   suffix such as Discord's `/slack` or `/github` takes another service's
///   body, and an exact shape is what keeps the token the last segment, which
///   is the one the shown address hides.
///
/// Outside production any host and path are accepted for a chat format, as
/// plain `http` is, so a developer can point one at a local receiver.
///
/// # Errors
/// Returns a user-safe message naming the rule the URL broke.
pub(crate) fn validate_destination(
    url: &str,
    format: Format,
    allow_insecure: bool,
) -> Result<Url, &'static str> {
    let parsed = validate_url(url, allow_insecure)?;
    if format.is_signed() {
        return Ok(parsed);
    }
    if ends_in_hidden_segment(&parsed) {
        return Err("Paste the whole webhook URL, or leave the address as it is.");
    }
    if allow_insecure {
        return Ok(parsed);
    }

    let host = parsed.host_str().unwrap_or_default();
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
        .unwrap_or_default();
    let is_number =
        |text: &str| !text.is_empty() && text.chars().all(|character| character.is_ascii_digit());

    match format {
        Format::Json => Ok(parsed),
        Format::Discord => {
            let is_discord_host = matches!(
                host,
                "discord.com" | "discordapp.com" | "canary.discord.com" | "ptb.discord.com"
            );
            let is_webhook = match segments.as_slice() {
                ["api", "webhooks", id, _token] => is_number(id),
                ["api", version, "webhooks", id, _token] => {
                    version.strip_prefix('v').is_some_and(is_number) && is_number(id)
                }
                _ => false,
            };
            if is_discord_host && is_webhook {
                Ok(parsed)
            } else {
                Err("Discord endpoints must be a Discord webhook URL, as Discord copies it.")
            }
        }
        Format::Slack => {
            if host == "hooks.slack.com" && matches!(segments.as_slice(), ["services", _, _, _]) {
                Ok(parsed)
            } else {
                Err("Slack endpoints must be a Slack incoming webhook URL, as Slack copies it.")
            }
        }
    }
}

/// Returns `true` when `submitted` is exactly the address a chat endpoint shows.
///
/// Compared as a URL rather than as text, so surrounding whitespace or the
/// marker percent-encoded (as a browser's URL parser writes it) still counts as
/// the shown address sent back unchanged.
pub(crate) fn is_shown_address(submitted: &str, shown: &str) -> bool {
    Url::parse(submitted.trim())
        .is_ok_and(|parsed| ends_in_hidden_segment(&parsed) && hidden_address(&parsed) == shown)
}

/// Returns `true` when the last segment of `destination`'s path is the hidden marker.
fn ends_in_hidden_segment(destination: &Url) -> bool {
    // The parser percent-encodes the marker, so both spellings are compared.
    const ENCODED: &str = "%E2%80%A6";
    destination
        .path_segments()
        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
        .is_some_and(|last| last == HIDDEN_SEGMENT || last.eq_ignore_ascii_case(ENCODED))
}

/// A chat endpoint's address as it is shown: its last path segment hidden.
///
/// Discord's and Slack's webhook addresses both end in the token that lets a
/// holder post to the channel, so the shown form keeps the host and the ids
/// before it, which are enough to recognize the channel, and drops the query.
pub(crate) fn hidden_address(destination: &Url) -> String {
    let origin = destination.origin().ascii_serialization();
    let segments: Vec<&str> = destination
        .path_segments()
        .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
        .unwrap_or_default();

    match segments.split_last() {
        Some((_hidden, kept)) if !kept.is_empty() => {
            format!("{origin}/{}/{HIDDEN_SEGMENT}", kept.join("/"))
        }
        _ => format!("{origin}/{HIDDEN_SEGMENT}"),
    }
}

#[cfg(test)]
mod tests {
    use url::Url;
    use uuid::Uuid;

    use super::{
        Format, Resource, hidden_address, is_shown_address, validate_destination, validate_url,
    };

    #[test]
    fn https_urls_are_accepted_and_normalized() {
        assert_eq!(
            validate_url("  https://example.com/hooks  ", false).map(String::from),
            Ok("https://example.com/hooks".to_owned()),
        );
        // A bare origin gains the root path the parser normalizes it to.
        assert_eq!(
            validate_url("https://example.com", false).map(String::from),
            Ok("https://example.com/".to_owned()),
        );
    }

    #[test]
    fn plain_http_is_a_development_convenience_only() {
        validate_url("http://localhost:4000/hooks", true).expect("development accepts plain http");

        let refused = validate_url("http://localhost:4000/hooks", false)
            .expect_err("production must refuse http");
        assert!(refused.contains("https"), "{refused}");
    }

    #[test]
    fn other_schemes_hosts_and_credentials_are_refused() {
        for url in [
            "ftp://example.com/hooks",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "not a url",
            "",
        ] {
            assert!(validate_url(url, true).is_err(), "must refuse {url:?}");
        }

        let credentials = validate_url("https://user:pass@example.com/hooks", false)
            .expect_err("credentials must be refused");
        assert!(credentials.contains("credentials"), "{credentials}");
    }

    #[test]
    fn in_production_a_chat_format_must_name_its_own_service() {
        let discord = "https://discord.com/api/webhooks/123/token";
        let slack = "https://hooks.slack.com/services/T0/B0/token";

        validate_destination(discord, Format::Discord, false).expect("a Discord webhook");
        validate_destination(
            "https://discord.com/api/v10/webhooks/123/token",
            Format::Discord,
            false,
        )
        .expect("a versioned Discord webhook");
        validate_destination(slack, Format::Slack, false).expect("a Slack webhook");
        validate_destination(discord, Format::Json, false).expect("JSON may go anywhere");

        for (url, format) in [
            (slack, Format::Discord),
            (discord, Format::Slack),
            ("https://example.com/api/webhooks/1/x", Format::Discord),
            ("https://discord.com/channels/1/2", Format::Discord),
            ("https://hooks.slack.com/workflows/1", Format::Slack),
            // Suffixed routes take another service's body, and would leave the
            // token in the shown address.
            (
                "https://discord.com/api/webhooks/123/SECRETTOKEN/slack",
                Format::Discord,
            ),
            (
                "https://discord.com/api/webhooks/123/SECRETTOKEN/github",
                Format::Discord,
            ),
            (
                "https://discord.com/api/webhooks/not-a-number/token",
                Format::Discord,
            ),
            (
                "https://hooks.slack.com/services/T0/B0/SECRETTOKEN/extra",
                Format::Slack,
            ),
        ] {
            assert!(
                validate_destination(url, format, false).is_err(),
                "{format} must refuse {url}",
            );
        }

        validate_destination("http://127.0.0.1:9/fake-discord", Format::Discord, true)
            .expect("development accepts a local receiver for any format");
    }

    #[test]
    fn a_shown_address_is_never_sealed_as_a_credential() {
        for (url, format) in [
            ("https://discord.com/api/webhooks/123/…", Format::Discord),
            (
                "https://discord.com/api/webhooks/123/%E2%80%A6",
                Format::Discord,
            ),
            ("https://hooks.slack.com/services/T0/B0/…", Format::Slack),
            ("http://127.0.0.1:9/api/webhooks/42/…", Format::Discord),
        ] {
            for allow_insecure in [false, true] {
                assert!(
                    validate_destination(url, format, allow_insecure).is_err(),
                    "{url} must be refused (insecure allowed: {allow_insecure})",
                );
            }
        }

        // Sent back as shown, however it is spelled, it is the same address.
        let shown = "https://discord.com/api/webhooks/123/…";
        assert!(is_shown_address(shown, shown));
        assert!(is_shown_address(&format!("  {shown} "), shown));
        assert!(is_shown_address(
            "https://discord.com/api/webhooks/123/%E2%80%A6",
            shown
        ));
        assert!(!is_shown_address(
            "https://discord.com/api/webhooks/999/…",
            shown
        ));
        assert!(!is_shown_address(
            "https://discord.com/api/webhooks/123/new-token",
            shown
        ));
    }

    #[test]
    fn a_chat_address_is_shown_without_its_token() {
        let shown = |url: &str| hidden_address(&Url::parse(url).expect("a valid URL"));

        assert_eq!(
            shown("https://discord.com/api/webhooks/123/s3cr3t?wait=true"),
            "https://discord.com/api/webhooks/123/…",
        );
        assert_eq!(
            shown("https://hooks.slack.com/services/T0/B0/s3cr3t"),
            "https://hooks.slack.com/services/T0/B0/…",
        );
        assert_eq!(
            shown("http://127.0.0.1:4000/hook"),
            "http://127.0.0.1:4000/…"
        );
        assert_eq!(shown("http://127.0.0.1:4000/"), "http://127.0.0.1:4000/…");
        assert!(!shown("https://discord.com/api/webhooks/123/s3cr3t/").contains("s3cr3t"));

        // Every address production accepts ends in its token, which is what
        // the shown form hides.
        for url in [
            "https://discord.com/api/webhooks/123/s3cr3t",
            "https://discord.com/api/v10/webhooks/123/s3cr3t?thread_id=9",
            "https://hooks.slack.com/services/T0/B0/s3cr3t",
        ] {
            let format = if url.contains("slack") {
                Format::Slack
            } else {
                Format::Discord
            };
            let destination = validate_destination(url, format, false).expect("a real address");
            assert!(!hidden_address(&destination).contains("s3cr3t"), "{url}");
        }
    }

    #[test]
    fn formats_render_as_the_values_stored_and_served() {
        assert_eq!(Format::Json.as_str(), "json");
        assert_eq!(Format::Discord.to_string(), "discord");
        assert_eq!(Format::Slack.as_str(), "slack");
        assert_eq!(
            serde_json::to_value(Format::Discord).expect("a format serializes"),
            "discord"
        );
        assert!(Format::Json.is_signed());
        assert!(!Format::Slack.is_signed());
    }

    #[test]
    fn a_resource_kind_matches_the_tables_check() {
        let id = Uuid::new_v4();
        assert!(Resource::parse("server", id).is_some());
        assert!(Resource::parse("BackupJob", id).is_some());
        assert!(Resource::parse("backup_job2", id).is_some());
        for kind in [
            "",
            "2fa",
            "_server",
            "server-name",
            "server.name",
            &"a".repeat(65),
        ] {
            assert!(Resource::parse(kind, id).is_none(), "must refuse {kind:?}");
        }
    }

    #[test]
    #[should_panic(expected = "resource kind")]
    fn a_malformed_kind_in_code_is_a_bug() {
        let _resource = Resource::new("not a kind", Uuid::new_v4());
    }
}
