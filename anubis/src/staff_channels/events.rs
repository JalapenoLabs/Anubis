//! The events a staff channel may subscribe to, and how each one reads.
//!
//! The framework declares its own (a sign-up, a new organization, an error
//! report filed or recurring, a credential changed, expiring, or refused, a
//! release going live, and a user report), each with a label, a description
//! for the settings screen, and a renderer. An application adds its own with
//! [`Events::declare`], using the same [`EventType`] outgoing webhooks are
//! declared with, so one renderer serves a team's webhook and a staff channel:
//!
//! ```
//! use anubis::chat::{ChatMessage, Tone};
//! use anubis::staff_channels::Events;
//! use anubis::webhooks::EventType;
//!
//! let events = Events::framework().declare(
//!     EventType::new("server.created", "Cloud server created", "A customer ordered a server.")
//!         .render(|payload| {
//!             let name = payload["name"].as_str().unwrap_or("A server");
//!             ChatMessage::new(format!("{name} was ordered")).tone(Tone::Success)
//!         }),
//! );
//!
//! assert!(events.is_event_type("server.created"));
//! assert!(events.is_event_type("account.signed_up"));
//! assert!(!events.is_event_type("project.created"));
//! ```
//!
//! Unlike a webhook endpoint, a staff channel subscribes only to what is
//! declared here: lifecycle events of an application's models are a team's
//! business, not its operators'.

use serde_json::Value as JsonValue;

use crate::chat::{ChatMessage, Tone};
use crate::credentials;
use crate::webhooks::{EventType, is_declarable, render_declared};

/// Someone created an account, by any path.
pub const ACCOUNT_SIGNED_UP: &str = "account.signed_up";

/// Someone created an organization beyond the personal one every account starts with.
pub const ORGANIZATION_CREATED: &str = "organization.created";

/// An error report was filed as a new issue in the tracker.
pub const ERROR_REPORT_FILED: &str = "error_report.filed";

/// An error report's open issue was told how often it happened since.
pub const ERROR_REPORT_RECURRING: &str = "error_report.recurring";

/// A credential was set, replaced, or cleared, or its expiry moved.
pub const CREDENTIAL_CHANGED: &str = credentials::CHANGED;

/// A credential's expiry is 14, 7, or 1 days away.
pub const CREDENTIAL_EXPIRING: &str = credentials::EXPIRING;

/// A provider refused a credential for the first time since it last worked.
pub const CREDENTIAL_FAILED: &str = credentials::FAILED;

/// A version of the application went live for the first time.
pub const RELEASE_LIVE: &str = "release.live";

/// Someone sent feedback or a bug report.
///
/// Emitted by [`crate::reporting::submit_user_report`] in the transaction that
/// stores the report, whether or not a tracker is configured to file it.
pub const USER_REPORT_SUBMITTED: &str = "user_report.submitted";

/// The event a test message carries.
///
/// Reserved: nothing may declare it and no channel subscribes to it, because a
/// test goes to one channel on an operator's request whatever it listens for.
pub const TEST_EVENT: &str = "staff_channel.test";

/// The events staff channels may subscribe to, in the order a screen lists them.
///
/// Starts from [`Events::framework`], which [`Default`] also gives, and grows
/// with the application's own [`Events::declare`]s.
#[derive(Debug, Clone)]
pub struct Events {
    declared: Vec<EventType>,
}

impl Events {
    /// The framework's own events, and nothing of the application's yet.
    #[must_use]
    pub fn framework() -> Self {
        Self {
            declared: vec![
                EventType::new(ACCOUNT_SIGNED_UP, "Sign-up", "Someone created an account.")
                    .render(signed_up),
                EventType::new(
                    ORGANIZATION_CREATED,
                    "New organization",
                    "Someone created an organization beyond the personal one every account \
                     starts with.",
                )
                .render(organization_created),
                EventType::new(
                    ERROR_REPORT_FILED,
                    "New error report",
                    "An internal error was filed as a new issue in the tracker.",
                )
                .render(error_report_filed),
                EventType::new(
                    ERROR_REPORT_RECURRING,
                    "Recurring error report",
                    "An error with an open issue kept happening; sent at most hourly.",
                )
                .render(error_report_recurring),
                EventType::new(
                    CREDENTIAL_CHANGED,
                    "Credential changed",
                    "A secret or setting was stored, replaced, or cleared, or its expiry moved.",
                )
                .render(credential_changed),
                EventType::new(
                    CREDENTIAL_EXPIRING,
                    "Credential expiring",
                    "A secret expires in 14, 7, or 1 days.",
                )
                .render(credential_expiring),
                EventType::new(
                    CREDENTIAL_FAILED,
                    "Credential refused",
                    "A provider refused a secret for the first time since it last worked.",
                )
                .render(credential_failed),
                EventType::new(
                    RELEASE_LIVE,
                    "Release live",
                    "A new version of the application went live.",
                )
                .render(release_live),
                EventType::new(
                    USER_REPORT_SUBMITTED,
                    "User report",
                    "Someone sent feedback or a bug report.",
                )
                .render(user_report_submitted),
            ],
        }
    }

    /// Adds the application's `event` to the events a channel may subscribe to.
    ///
    /// # Panics
    /// Panics when the event type is not `<subject>.<event>` in snake case, is
    /// [`TEST_EVENT`], or is declared already, the framework's own included.
    /// Declarations are code the application runs at boot, so each of these is
    /// a programming mistake that should stop the boot rather than leave an
    /// event no channel can subscribe to.
    #[must_use]
    pub fn declare(mut self, event: EventType) -> Self {
        assert!(
            is_declarable(event.event_type()),
            "staff channel event {:?} must be <subject>.<event>, each half in snake case",
            event.event_type(),
        );
        assert!(
            event.event_type() != TEST_EVENT,
            "staff channel event {TEST_EVENT:?} is reserved for test messages",
        );
        assert!(
            self.get(event.event_type()).is_none(),
            "staff channel event {:?} is declared twice",
            event.event_type(),
        );

        self.declared.push(event);
        self
    }

    /// Returns `true` when a channel may subscribe to `candidate`.
    #[must_use]
    pub fn is_event_type(&self, candidate: &str) -> bool {
        self.get(candidate).is_some()
    }

    /// The declaration of `event_type`.
    #[must_use]
    pub fn get(&self, event_type: &str) -> Option<&EventType> {
        self.declared
            .iter()
            .find(|declared| declared.event_type() == event_type)
    }

    /// Every declared event, the framework's first, in the order declared.
    pub fn iter(&self) -> impl Iterator<Item = &EventType> {
        self.declared.iter()
    }

    /// What a screen calls `event_type`: its label, or the name itself when undeclared.
    #[must_use]
    pub fn label<'a>(&'a self, event_type: &'a str) -> &'a str {
        if event_type == TEST_EVENT {
            return "Test message";
        }
        self.get(event_type)
            .map_or(event_type, |declared| declared.label())
    }

    /// The message a channel shows for one event, before it is redacted.
    ///
    /// The declared renderer, or for an event declared without one (or since
    /// undeclared) its label and the payload's top-level values, as a webhook
    /// endpoint shows them.
    pub fn render(&self, event_type: &str, payload: &JsonValue) -> ChatMessage {
        if event_type == TEST_EVENT {
            return ChatMessage::new("Staff channel test")
                .body("This channel is connected. The events it subscribes to arrive here.");
        }
        render_declared(self.get(event_type), event_type, payload)
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::framework()
    }
}

/// `payload[key]` as text, or nothing when it is absent or not a string.
fn text<'a>(payload: &'a JsonValue, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(JsonValue::as_str)
}

/// `account.signed_up`: who they are is left out, since every address is redacted.
fn signed_up(payload: &JsonValue) -> ChatMessage {
    let mut message = ChatMessage::new("New sign-up").tone(Tone::Success);
    if let Some(domain) = text(payload, "email_domain") {
        message = message.field("Email domain", domain);
    }
    message
}

fn organization_created(payload: &JsonValue) -> ChatMessage {
    let name = text(payload, "name").unwrap_or("An organization");
    let mut message = ChatMessage::new(format!("New organization: {name}")).tone(Tone::Success);
    if let Some(creator) = text(payload, "created_by") {
        message = message.field("Created by", creator);
    }
    message
}

fn error_report_filed(payload: &JsonValue) -> ChatMessage {
    let title = text(payload, "title").unwrap_or("An internal error");
    let mut message = ChatMessage::new(format!("New error: {title}")).tone(Tone::Danger);
    if let Some(closed) = payload.get("recurrence_of").and_then(JsonValue::as_i64) {
        message = message.body(format!("It came back after issue #{closed} was closed."));
    }
    if let Some(source) = text(payload, "source") {
        message = message.field("Source", source);
    }
    if let Some(occurrences) = payload.get("occurrences").and_then(JsonValue::as_i64) {
        message = message.field("Occurrences", occurrences.to_string());
    }
    if let Some(issue) = text(payload, "issue_url") {
        message = message.link(issue);
    }
    message
}

fn error_report_recurring(payload: &JsonValue) -> ChatMessage {
    let title = text(payload, "title").unwrap_or("An internal error");
    let since = payload
        .get("occurrences_since")
        .and_then(JsonValue::as_i64)
        .unwrap_or_default();
    let total = payload
        .get("occurrences")
        .and_then(JsonValue::as_i64)
        .unwrap_or_default();
    let mut message = ChatMessage::new(format!("Error recurring: {title}"))
        .tone(Tone::Warning)
        .body(format!(
            "{since} more since it was last reported, {total} in all."
        ));
    if let Some(issue) = text(payload, "issue_url") {
        message = message.link(issue);
    }
    message
}

/// `credential.changed`, from the store's own [`credentials::Event::Changed`].
fn credential_changed(payload: &JsonValue) -> ChatMessage {
    let label = text(payload, "label").unwrap_or("A credential");
    let what = match text(payload, "change") {
        Some("set") => "was stored",
        Some("replaced") => "was replaced",
        Some("cleared") => "was cleared",
        Some("expiry_changed") => "has a new expiry",
        _ => "changed",
    };
    let by = text(payload, "by").unwrap_or("The system");
    ChatMessage::new(format!("{label} {what}"))
        .tone(Tone::Warning)
        .field("By", by)
}

fn credential_expiring(payload: &JsonValue) -> ChatMessage {
    let label = text(payload, "label").unwrap_or("A credential");
    let title = match payload.get("days_left").and_then(JsonValue::as_i64) {
        Some(0) => format!("{label} has expired"),
        Some(1) => format!("{label} expires tomorrow"),
        Some(days) => format!("{label} expires in {days} days"),
        None => format!("{label} expires soon"),
    };
    let mut message = ChatMessage::new(title).tone(Tone::Warning);
    if let Some(expires_at) = text(payload, "expires_at") {
        message = message.field("Expires", expires_at);
    }
    message
}

fn credential_failed(payload: &JsonValue) -> ChatMessage {
    let label = text(payload, "label").unwrap_or("A credential");
    let mut message = ChatMessage::new(format!("{label} was refused")).tone(Tone::Danger);
    if let Some(refusal) = text(payload, "refusal") {
        message = message.body(refusal);
    }
    message
}

/// `user_report.submitted`: what the person wrote, and where from.
///
/// Names the account by its id, as the filed issue does. The address a reply
/// goes to stays in the deployment, and the message is redacted on its way out
/// like every other.
fn user_report_submitted(payload: &JsonValue) -> ChatMessage {
    let (title, tone) = match text(payload, "kind") {
        Some("bug") => ("New bug report", Tone::Warning),
        _ => ("New feedback", Tone::Info),
    };
    let mut message = ChatMessage::new(title).tone(tone);
    if let Some(body) = text(payload, "message") {
        message = message.body(body);
    }
    if let Some(page) = text(payload, "page") {
        message = message.field("Page", page);
    }
    if let Some(build) = text(payload, "build") {
        message = message.field("Build", build);
    }
    let from = text(payload, "account_id").unwrap_or("Not signed in");
    message.field("Account", from)
}

fn release_live(payload: &JsonValue) -> ChatMessage {
    let version = text(payload, "version").unwrap_or("A new version");
    let mut message = ChatMessage::new(format!("Release {version} is live")).tone(Tone::Success);
    if let Some(previous) = text(payload, "previous_version") {
        message = message.field("Previous", previous);
    }
    message
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        ACCOUNT_SIGNED_UP, CREDENTIAL_CHANGED, ERROR_REPORT_FILED, Events, RELEASE_LIVE,
        TEST_EVENT, USER_REPORT_SUBMITTED,
    };
    use crate::chat::ChatMessage;
    use crate::credentials::{Change, Event};
    use crate::webhooks::EventType;

    #[test]
    fn the_framework_declares_its_events_and_the_application_adds_its_own() {
        let events = Events::framework().declare(EventType::new(
            "server.created",
            "Server created",
            "A server was ordered.",
        ));

        for event_type in [
            ACCOUNT_SIGNED_UP,
            ERROR_REPORT_FILED,
            CREDENTIAL_CHANGED,
            RELEASE_LIVE,
            USER_REPORT_SUBMITTED,
            "server.created",
        ] {
            assert!(events.is_event_type(event_type), "{event_type}");
        }
        assert!(
            !events.is_event_type(TEST_EVENT),
            "a test is never subscribed to"
        );
        assert!(
            !events.is_event_type("project.created"),
            "a model's lifecycle events are a team's, not its operators'",
        );
        assert_eq!(events.label("server.created"), "Server created");
        assert_eq!(events.label(TEST_EVENT), "Test message");
    }

    #[test]
    #[should_panic(expected = "declared twice")]
    fn a_framework_event_cannot_be_declared_again() {
        let _events = Events::framework().declare(EventType::new(
            ACCOUNT_SIGNED_UP,
            "Sign-up",
            "Someone signed up.",
        ));
    }

    #[test]
    #[should_panic(expected = "reserved")]
    fn the_test_event_is_reserved() {
        let _events = Events::framework().declare(EventType::new(TEST_EVENT, "Test", "A test."));
    }

    #[test]
    fn a_credential_event_reads_from_the_store_s_own_shape() {
        let event = Event::Changed {
            name: "STRIPE_SECRET_KEY".to_owned(),
            label: "Stripe Secret key".to_owned(),
            change: Change::Replaced,
            by: Some("Ada Lovelace".to_owned()),
        };
        let payload = serde_json::to_value(&event).expect("an event serializes");

        let message = Events::framework().render(CREDENTIAL_CHANGED, &payload);

        assert_eq!(message.title(), "Stripe Secret key was replaced");
        let discord = message.to_discord();
        assert_eq!(discord["embeds"][0]["fields"][0]["value"], "Ada Lovelace");
    }

    #[test]
    fn an_error_report_links_to_its_issue() {
        let message = Events::framework().render(
            ERROR_REPORT_FILED,
            &json!({
                "title": "[server] the database refused",
                "source": "server",
                "occurrences": 1,
                "issue_url": "https://github.com/acme/app/issues/7",
                "recurrence_of": 3,
            }),
        );

        let slack = message.to_slack();
        let heading = slack["blocks"][0]["text"]["text"]
            .as_str()
            .expect("a heading");
        assert!(
            heading.contains("https://github.com/acme/app/issues/7"),
            "{heading}"
        );
        assert!(
            slack["blocks"][1]["text"]["text"]
                .as_str()
                .is_some_and(|body| body.contains("#3")),
            "{slack}",
        );
    }

    #[test]
    fn an_event_declared_without_a_renderer_reads_by_its_label() {
        let events = Events::framework().declare(EventType::new(
            "server.created",
            "Server created",
            "A server was ordered.",
        ));

        let message = events.render("server.created", &json!({ "region": "us-east" }));

        assert_eq!(
            message,
            ChatMessage::new("Server created").field("region", "us-east")
        );
    }

    #[test]
    fn a_user_report_reads_as_what_the_person_wrote() {
        let bug = Events::framework().render(
            USER_REPORT_SUBMITTED,
            &json!({
                "kind": "bug",
                "message": "The save button does nothing",
                "page": "/settings",
                "build": "1.4.0",
                "account_id": "7f0c2b9e-0000-4000-8000-000000000000",
            }),
        );
        assert_eq!(bug.title(), "New bug report");
        let discord = bug.to_discord();
        assert_eq!(
            discord["embeds"][0]["description"],
            "The save button does nothing"
        );
        let fields: Vec<(&str, &str)> = discord["embeds"][0]["fields"]
            .as_array()
            .expect("the fields are a list")
            .iter()
            .map(|field| {
                (
                    field["name"].as_str().unwrap_or_default(),
                    field["value"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        assert!(fields.contains(&("Build", "1.4.0")), "{fields:?}");

        let unquoted = Events::framework().render(
            USER_REPORT_SUBMITTED,
            &json!({ "kind": "bug", "message": null, "page": "/settings" }),
        );
        assert!(
            unquoted.to_discord()["embeds"][0]
                .get("description")
                .is_none(),
            "a report announced without its message says nothing of it"
        );

        let anonymous = Events::framework().render(
            USER_REPORT_SUBMITTED,
            &json!({ "kind": "feedback", "message": "Love it" }),
        );
        assert_eq!(anonymous.title(), "New feedback");
        assert_eq!(
            anonymous.to_discord()["embeds"][0]["fields"][0]["value"],
            "Not signed in"
        );
    }
}
