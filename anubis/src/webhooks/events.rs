//! The events an application declares, and how each reads in a chat channel.
//!
//! Every scaffolded model already publishes `<model>.created`, `.updated`, and
//! `.destroyed`, and the framework accepts those by their shape. Anything else
//! an application emits (a server starting, a player joining, an incident
//! opening) is declared here once, with the label and description a settings
//! screen shows beside it, and optionally a renderer that turns its payload
//! into the [`ChatMessage`] a Discord or Slack endpoint receives:
//!
//! ```
//! use anubis::chat::{ChatMessage, Tone};
//! use anubis::webhooks::{EventType, Events};
//!
//! let events = Events::new()
//!     .declare(
//!         EventType::new("server.started", "Server started", "A server finished starting.")
//!             .render(|payload| {
//!                 let name = payload["name"].as_str().unwrap_or("A server");
//!                 ChatMessage::new(format!("{name} started")).tone(Tone::Success)
//!             }),
//!     )
//!     .declare(EventType::new(
//!         "player.joined",
//!         "Player joined",
//!         "Someone joined a server.",
//!     ));
//!
//! assert!(events.is_event_type("server.started"));
//! assert!(events.is_event_type("project.created"));
//! assert!(!events.is_event_type("server.exploded"));
//! ```
//!
//! An event with no renderer of its own, which includes every lifecycle event,
//! reads in a channel through [`Events::render`]'s default: its label (or its
//! name, made readable) as the title and the payload's top-level values as
//! fields.

use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::chat::{ChatMessage, MAX_FIELDS};

/// The event a test delivery carries.
///
/// Reserved: an application may not declare it, and no endpoint subscribes to
/// it, because a test is sent to one endpoint on a person's request whatever
/// that endpoint listens for.
pub const TEST_EVENT: &str = "webhook.test";

/// Turns an event's payload into the message a chat channel shows.
type Renderer = Arc<dyn Fn(&JsonValue) -> ChatMessage + Send + Sync>;

/// One event an application declares, beyond the lifecycle events of its models.
///
/// Built with [`EventType::new`] and handed to [`Events::declare`], which
/// checks it. Serializes as the settings screen reads it: the event type, its
/// label, and its description.
#[derive(Clone, Serialize)]
#[expect(
    clippy::struct_field_names,
    reason = "`event_type` is the wire name a delivery and a subscription already use"
)]
pub struct EventType {
    event_type: String,
    label: String,
    description: String,
    #[serde(skip)]
    renderer: Option<Renderer>,
}

impl EventType {
    /// Declares `event_type`, shown to people as `label` and `description`.
    ///
    /// The type is `<subject>.<event>`, each half in snake case, the way the
    /// lifecycle events are spelled: `server.started`, `player.joined`. The
    /// label and description are the English a settings screen shows; a
    /// translated application looks its own copy up by the event type.
    #[must_use]
    pub fn new(
        event_type: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            event_type: event_type.into(),
            label: label.into(),
            description: description.into(),
            renderer: None,
        }
    }

    /// Renders this event's payload for Discord and Slack endpoints with `render`.
    ///
    /// The payload is the JSON the event was emitted with, read back from the
    /// delivery, so the renderer runs at send time and again on a redelivery.
    #[must_use]
    pub fn render(
        mut self,
        render: impl Fn(&JsonValue) -> ChatMessage + Send + Sync + 'static,
    ) -> Self {
        self.renderer = Some(Arc::new(render));
        self
    }

    /// The event type, e.g. `server.started`.
    #[must_use]
    pub fn event_type(&self) -> &str {
        &self.event_type
    }

    /// What a settings screen calls the event.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// One sentence saying when the event happens.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }
}

impl Debug for EventType {
    /// Written by hand because a renderer is a closure, which has no `Debug`.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventType")
            .field("event_type", &self.event_type)
            .field("label", &self.label)
            .field("renderer", &self.renderer.is_some())
            .finish_non_exhaustive()
    }
}

/// The events an application declares, in the order it declared them.
///
/// Empty by default, which accepts exactly the lifecycle events of the
/// application's models, as the framework always has.
#[derive(Debug, Clone, Default)]
pub struct Events {
    declared: Vec<EventType>,
}

impl Events {
    /// No declared events: only the lifecycle events are accepted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `event` to the declared events.
    ///
    /// # Panics
    /// Panics when the event type is not `<subject>.<event>` in snake case, is
    /// [`TEST_EVENT`], or was declared already. Declarations are code the
    /// application runs at boot, so each of these is a programming mistake
    /// that should stop the boot rather than leave an event nobody can
    /// subscribe to.
    #[must_use]
    pub fn declare(mut self, event: EventType) -> Self {
        assert!(
            is_declarable(&event.event_type),
            "webhook event {:?} must be <subject>.<event>, each half in snake case",
            event.event_type,
        );
        assert!(
            event.event_type != TEST_EVENT,
            "webhook event {TEST_EVENT:?} is reserved for test deliveries",
        );
        assert!(
            self.get(&event.event_type).is_none(),
            "webhook event {:?} is declared twice",
            event.event_type,
        );

        self.declared.push(event);
        self
    }

    /// Returns `true` when an endpoint may subscribe to `candidate`.
    ///
    /// That is a lifecycle event of any model ([`super::is_event_type`]) or an
    /// event this application declared.
    #[must_use]
    pub fn is_event_type(&self, candidate: &str) -> bool {
        super::is_event_type(candidate) || self.get(candidate).is_some()
    }

    /// The declaration of `event_type`, when the application declared it.
    #[must_use]
    pub fn get(&self, event_type: &str) -> Option<&EventType> {
        self.declared
            .iter()
            .find(|declared| declared.event_type == event_type)
    }

    /// Every declared event, in the order it was declared.
    pub fn iter(&self) -> impl Iterator<Item = &EventType> {
        self.declared.iter()
    }

    /// The message a chat channel shows for one delivery of `event_type`.
    ///
    /// A declared renderer wins. Otherwise the title is the event's label, or
    /// its name made readable (`project.created` reads "Project created"), and
    /// the payload's top-level text, numbers, and booleans become fields.
    pub fn render(&self, event_type: &str, payload: &JsonValue) -> ChatMessage {
        if event_type == TEST_EVENT {
            return ChatMessage::new("Webhook test").body(
                "This channel is connected. The events its endpoint subscribes to arrive here.",
            );
        }

        render_declared(self.get(event_type), event_type, payload)
    }
}

/// The message for one event of `event_type`, declared as `declared` or not at all.
///
/// A declared renderer wins. Otherwise the title is the declaration's label,
/// or the event's name made readable, and the payload's top-level text,
/// numbers, and booleans become fields. Shared with the staff channels, whose
/// events are declared with the same [`EventType`].
pub(crate) fn render_declared(
    declared: Option<&EventType>,
    event_type: &str,
    payload: &JsonValue,
) -> ChatMessage {
    if let Some(renderer) = declared.and_then(|declared| declared.renderer.as_ref()) {
        return renderer(payload);
    }

    let title = declared.map_or_else(|| readable(event_type), |declared| declared.label.clone());
    let mut message = ChatMessage::new(title);

    match payload {
        JsonValue::Object(entries) => {
            let scalars = entries
                .iter()
                .filter_map(|(name, value)| scalar_text(value).map(|text| (name, text)))
                .take(MAX_FIELDS);
            for (name, text) in scalars {
                message = message.field(name.as_str(), text);
            }
        }
        other => {
            if let Some(text) = scalar_text(other) {
                message = message.body(text);
            }
        }
    }

    message
}

/// A JSON value shown as text, or `None` for nulls, arrays, and objects.
///
/// Nested values have no readable one-line form, so the default rendering
/// leaves them to the JSON format, which carries the payload whole.
fn scalar_text(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(text) => Some(text.clone()),
        JsonValue::Number(number) => Some(number.to_string()),
        JsonValue::Bool(flag) => Some(flag.to_string()),
        JsonValue::Null | JsonValue::Array(_) | JsonValue::Object(_) => None,
    }
}

/// `project.created` as a person reads it: "Project created".
fn readable(event_type: &str) -> String {
    let spaced = event_type.replace(['.', '_'], " ");
    let mut characters = spaced.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// Returns `true` when `segment` is one snake-case word or phrase.
///
/// Lowercase letters, digits, and inner underscores; no leading or trailing
/// underscore. Shared by both halves of a declared event and by the model
/// half of a lifecycle event.
pub(super) fn is_snake_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
        && !segment.starts_with('_')
        && !segment.ends_with('_')
}

/// Returns `true` when `event_type` may be declared: `<subject>.<event>`.
pub(crate) fn is_declarable(event_type: &str) -> bool {
    event_type
        .split_once('.')
        .is_some_and(|(subject, event)| is_snake_segment(subject) && is_snake_segment(event))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{EventType, Events, TEST_EVENT, readable};
    use crate::chat::ChatMessage;

    fn catalog() -> Events {
        Events::new()
            .declare(
                EventType::new(
                    "server.started",
                    "Server started",
                    "A server finished starting.",
                )
                .render(|payload| {
                    ChatMessage::new(format!(
                        "{} started",
                        payload["name"].as_str().unwrap_or("A server")
                    ))
                }),
            )
            .declare(EventType::new(
                "player.joined",
                "Player joined",
                "Someone joined a server.",
            ))
    }

    #[test]
    fn declared_and_lifecycle_events_are_accepted_and_nothing_else() {
        let events = catalog();

        assert!(events.is_event_type("server.started"));
        assert!(events.is_event_type("player.joined"));
        assert!(events.is_event_type("project.created"));
        assert!(!events.is_event_type("server.stopped"));
        assert!(
            !events.is_event_type(TEST_EVENT),
            "a test is never subscribed to"
        );
        assert!(!Events::new().is_event_type("server.started"));
    }

    #[test]
    fn a_declared_renderer_wins() {
        let message = catalog().render("server.started", &json!({ "name": "Survival" }));
        assert_eq!(
            message.to_discord()["embeds"][0]["title"],
            "Survival started"
        );
    }

    #[test]
    fn an_event_without_a_renderer_shows_its_label_and_its_scalar_values() {
        let message = catalog().render(
            "player.joined",
            &json!({ "player": "Steve", "count": 4, "online": true, "skin": { "url": "x" } }),
        );
        let embed = &message.to_discord()["embeds"][0];

        assert_eq!(embed["title"], "Player joined");
        let mut names: Vec<&str> = embed["fields"]
            .as_array()
            .expect("the scalars are fields")
            .iter()
            .filter_map(|field| field["name"].as_str())
            .collect();
        // A JSON object's key order depends on serde_json's features, which
        // the whole dependency graph decides, so the test compares sets.
        names.sort_unstable();
        assert_eq!(
            names,
            ["count", "online", "player"],
            "nested values are left out"
        );
    }

    #[test]
    fn a_blank_value_in_the_payload_is_no_field() {
        let message = Events::new().render(
            "project.updated",
            &json!({ "name": "Survival", "description": "", "notes": "  " }),
        );
        let rendered = message.to_discord();
        let fields = rendered["embeds"][0]["fields"]
            .as_array()
            .expect("the name is a field");
        assert_eq!(fields.len(), 1, "{rendered}");
        assert_eq!(fields[0]["name"], "name");
    }

    #[test]
    fn a_lifecycle_event_reads_as_its_name() {
        let message = Events::new().render("applied_tag.destroyed", &json!({ "id": "1" }));
        assert_eq!(
            message.to_slack()["text"],
            "Applied tag destroyed",
            "the default title is the event made readable",
        );
        assert_eq!(readable("project.created"), "Project created");
        assert_eq!(readable(""), "");
    }

    #[test]
    fn a_test_delivery_has_a_message_of_its_own() {
        let message = Events::new().render(TEST_EVENT, &json!({}));
        assert_eq!(message.to_discord()["embeds"][0]["title"], "Webhook test");
    }

    #[test]
    #[should_panic(expected = "snake case")]
    fn a_malformed_declaration_stops_the_boot() {
        let _events = Events::new().declare(EventType::new("ServerStarted", "x", "y"));
    }

    #[test]
    #[should_panic(expected = "reserved")]
    fn the_test_event_cannot_be_declared() {
        let _events = Events::new().declare(EventType::new(TEST_EVENT, "x", "y"));
    }

    #[test]
    #[should_panic(expected = "declared twice")]
    fn an_event_cannot_be_declared_twice() {
        let _events = catalog().declare(EventType::new("player.joined", "x", "y"));
    }
}
