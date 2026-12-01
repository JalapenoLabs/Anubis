//! Asking the person for input in the middle of a tool call.
//!
//! The 2026-07-28 revision has no server-to-client requests on a stateless
//! endpoint. A tool that needs something from the person answers
//! [`InputRequests`] instead of a result: the client asks the person, then
//! calls the tool again with the same arguments and their answers, which the
//! tool reads through [`ToolCall::elicited`](super::ToolCall::elicited). That is
//! the multi round-trip request pattern (SEP-2322), and it needs no state on
//! the server between the two calls.
//!
//! # Two modes, and which to use
//!
//! - **Form** ([`Elicitation::form`]): the client shows a small form built
//!   from a flat JSON Schema of strings, numbers, booleans, and enums, and the
//!   answer comes back through the client. For a confirmation, a choice, or a
//!   short note.
//! - **URL** ([`Elicitation::url`]): the client asks the person's consent and
//!   opens a page of this application in their browser; nothing they type
//!   there passes through the client. The specification requires this mode
//!   for passwords, API keys, access tokens, and payment details. The tool
//!   learns the outcome from its own records on the next call, never from the
//!   client, whose answer only says the person agreed to open the page.
//!
//! A client declares which modes it supports, per request, and a server must
//! never send one it did not declare. [`ToolCall::can_elicit`](super::ToolCall::can_elicit)
//! answers that, so a tool can fall back: to a URL the person opens
//! themselves, or to a status they can ask again for.
//!
//! # What carries over between the two calls
//!
//! The retry arrives as an independent request, possibly at another instance.
//! What it needs from the first call travels in `requestState`, which the
//! client must echo but could tamper with. The framework seals it with the
//! deployment's secret key (AES-256-GCM, [`crate::auth::secret_box`]) around
//! everything it must hold the retry to, as the specification asks: the grant
//! the first call came from, the tool, a digest of its arguments, what was
//! asked and in which mode, an expiry, and a value of the tool's own
//! ([`InputRequests::state`]). A retry whose state fails any of those is
//! refused with a tool error naming the fix, starting the call again.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use rmcp::model::{
    ElicitRequest, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationSchema,
    InputRequest, InputRequiredResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::secret_box::{self, SecretKey};

/// How long the person has to answer before the retry is refused.
///
/// Long enough to read a form or finish a page in the browser, short enough
/// that a sealed state copied out of a log is stale by the time anybody reads
/// it. The specification asks for a short expiry for exactly that reason.
const STATE_TTL: Duration = Duration::minutes(15);

/// The version of the sealed state's shape, so a change to it can refuse the
/// old shape by name rather than by a parse failure.
const STATE_VERSION: u8 = 1;

/// One thing a tool asks the person for.
#[derive(Debug, Clone, PartialEq)]
pub struct Elicitation {
    message: String,
    mode: Mode,
}

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Form { schema: Value },
    Url { url: String },
}

/// The ways a client can show an [`Elicitation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElicitationMode {
    /// A form the client draws from a flat JSON Schema.
    Form,
    /// A page of this application the client opens in the person's browser.
    Url,
}

impl Elicitation {
    /// A form: `message` says why it is asked, and `schema` is the flat JSON
    /// Schema of the answer.
    ///
    /// The schema is an object whose properties are strings, numbers,
    /// integers, booleans, or enums (multi-select enums are the one array
    /// allowed), which is what the specification lets a client draw. Anything
    /// else is a bug in the tool, logged and answered as
    /// [`super::ToolError::internal`] when the tool answers it. Never ask for
    /// a password, an API key, a token, or a payment detail this way; that is
    /// what [`Elicitation::url`] is for.
    #[must_use]
    pub fn form(message: impl Into<String>, schema: Value) -> Self {
        Self {
            message: message.into(),
            mode: Mode::Form { schema },
        }
    }

    /// A page of this application at `url` the person opens in their browser.
    ///
    /// The page must identify the person by their own session and check they
    /// are the one the tool was called for: the specification warns that the
    /// URL can be passed to somebody else. It must not be pre-authenticated
    /// and must carry nothing about the person in its query.
    #[must_use]
    pub fn url(message: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            mode: Mode::Url { url: url.into() },
        }
    }

    pub(crate) fn mode(&self) -> ElicitationMode {
        match self.mode {
            Mode::Form { .. } => ElicitationMode::Form,
            Mode::Url { .. } => ElicitationMode::Url,
        }
    }
}

/// What the person answered to one [`Elicitation`].
#[derive(Debug, Clone, PartialEq)]
pub enum Elicited {
    /// They submitted. A form's answer is its content, already checked against
    /// the schema it was asked with; a page's is empty, since accepting only
    /// says they agreed to open it.
    Accepted(Map<String, Value>),
    /// They explicitly refused.
    Declined,
    /// They dismissed it without choosing.
    Cancelled,
}

/// A tool's answer when it needs the person's input before it can finish.
///
/// ```ignore
/// if let Some(Elicited::Accepted(_)) = call.elicited("confirm") {
///     return rerun(&call).await;
/// }
/// Ok(InputRequests::new().elicit(
///     "confirm",
///     Elicitation::form(
///         format!("Re-run the entry for {}?", entry.sample),
///         json!({ "type": "object", "properties": {} }),
///     ),
/// ))
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InputRequests {
    pub(crate) asks: BTreeMap<String, Elicitation>,
    pub(crate) state: Option<Value>,
}

impl InputRequests {
    /// Nothing asked yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks `elicitation`, whose answer the retry reads under `key`.
    #[must_use]
    pub fn elicit(mut self, key: impl Into<String>, elicitation: Elicitation) -> Self {
        self.asks.insert(key.into(), elicitation);
        self
    }

    /// Carries `state` to the retry, sealed, where
    /// [`ToolCall::state`](super::ToolCall::state) reads it back.
    ///
    /// For what the tool decided before asking and must not decide again: an
    /// id it looked up, a choice it offered. Never a secret: the seal stops a
    /// client changing it, and the deployment's key is what keeps it unread.
    #[must_use]
    pub fn state(mut self, state: Value) -> Self {
        self.state = Some(state);
        self
    }
}

/// What a tool call is held to when it comes back with answers: everything
/// the first call sealed into `requestState`.
#[derive(Debug, Serialize, Deserialize)]
struct Sealed {
    version: u8,
    grant: Uuid,
    tool: String,
    arguments: String,
    expires_at: DateTime<Utc>,
    asked: BTreeMap<String, Asked>,
    state: Option<Value>,
}

/// One ask, as the retry must check its answer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum Asked {
    Form { schema: Value },
    Url,
}

/// The call a sealed state belongs to: who, which tool, with what.
pub(crate) struct Origin<'a> {
    pub(crate) grant: Uuid,
    pub(crate) tool: &'a str,
    pub(crate) arguments: &'a Map<String, Value>,
}

impl Origin<'_> {
    /// A digest of the arguments, independent of the order the client wrote
    /// their keys in, so a retry is held to the same request and nothing else.
    fn arguments_digest(&self) -> String {
        let canonical = canonical(&Value::Object(self.arguments.clone()));
        let digest = Sha256::digest(canonical.to_string().as_bytes());
        data_encoding::HEXLOWER.encode(&digest)
    }
}

/// `value` with every object's keys in sorted order, so two spellings of one
/// JSON value serialize identically whatever order `serde_json` keeps.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let sorted: BTreeMap<&String, Value> = object
                .iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect();
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, value)| (key.clone(), value))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        scalar => scalar.clone(),
    }
}

/// Why an [`InputRequests`] cannot be sent, for the log: each is a bug in the
/// tool that answered it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AskFailure {
    /// It asked nothing, which the specification forbids answering.
    Empty,
    /// It asked in a mode the client did not declare.
    Undeclared(String),
    /// A form's schema is not one a client can draw.
    Schema(String),
}

impl std::fmt::Display for AskFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("it asked for nothing"),
            Self::Undeclared(key) => {
                write!(f, "it asked {key:?} in a mode the client did not declare")
            }
            Self::Schema(key) => write!(f, "the form {key:?} has a schema a client cannot draw"),
        }
    }
}

impl InputRequests {
    /// The protocol's `input_required` result, its state sealed under `key`.
    pub(crate) fn into_result(
        self,
        key: &SecretKey,
        origin: &Origin<'_>,
        supports: impl Fn(ElicitationMode) -> bool,
    ) -> Result<InputRequiredResult, AskFailure> {
        if self.asks.is_empty() {
            return Err(AskFailure::Empty);
        }

        let mut requests = BTreeMap::new();
        let mut asked = BTreeMap::new();
        for (name, elicitation) in self.asks {
            if !supports(elicitation.mode()) {
                return Err(AskFailure::Undeclared(name));
            }
            let (params, record) = match elicitation.mode {
                Mode::Form { schema } => {
                    let requested_schema: ElicitationSchema =
                        serde_json::from_value(schema.clone())
                            .map_err(|_error| AskFailure::Schema(name.clone()))?;
                    let params = ElicitRequestParams::FormElicitationParams {
                        meta: None,
                        message: elicitation.message,
                        requested_schema,
                    };
                    (params, Asked::Form { schema })
                }
                Mode::Url { url } => {
                    let params = ElicitRequestParams::UrlElicitationParams {
                        meta: None,
                        message: elicitation.message,
                        url,
                        elicitation_id: Uuid::new_v4().to_string(),
                    };
                    (params, Asked::Url)
                }
            };
            requests.insert(
                name.clone(),
                InputRequest::Elicitation(ElicitRequest::new(params)),
            );
            asked.insert(name, record);
        }

        let sealed = Sealed {
            version: STATE_VERSION,
            grant: origin.grant,
            tool: origin.tool.to_owned(),
            arguments: origin.arguments_digest(),
            expires_at: Utc::now() + STATE_TTL,
            asked,
            state: self.state,
        };
        let plaintext = serde_json::to_string(&sealed)
            .expect("a sealed state is JSON values and strings, which always serialize");
        Ok(InputRequiredResult::new(
            Some(requests),
            Some(secret_box::encrypt(key, &plaintext)),
        ))
    }
}

/// The answers a retry brought, checked against what the first call asked.
#[derive(Debug, Default)]
pub(crate) struct Answers {
    pub(crate) elicited: BTreeMap<String, Elicited>,
    pub(crate) state: Option<Value>,
}

/// Why a retry's `requestState` is refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StateRefusal {
    /// It does not open under this deployment's key, or is not the shape this
    /// framework seals: tampered with, or not ours.
    Unreadable,
    /// It belongs to another grant, another tool, or other arguments.
    Elsewhere,
    /// The person took longer than [`STATE_TTL`].
    Expired,
}

/// Opens a retry's `requestState` and reads its `inputResponses` against it.
///
/// An answer to something never asked is ignored, as the specification says;
/// a form answer that fails the schema it was asked with is dropped, so the
/// tool sees it as unanswered and asks again.
pub(crate) fn read_answers(
    key: &SecretKey,
    origin: &Origin<'_>,
    request_state: &str,
    responses: Option<&BTreeMap<String, Value>>,
) -> Result<Answers, StateRefusal> {
    let plaintext =
        secret_box::decrypt(key, request_state).map_err(|_error| StateRefusal::Unreadable)?;
    let sealed: Sealed =
        serde_json::from_str(&plaintext).map_err(|_error| StateRefusal::Unreadable)?;
    if sealed.version != STATE_VERSION {
        return Err(StateRefusal::Unreadable);
    }
    if sealed.grant != origin.grant
        || sealed.tool != origin.tool
        || sealed.arguments != origin.arguments_digest()
    {
        return Err(StateRefusal::Elsewhere);
    }
    if sealed.expires_at <= Utc::now() {
        return Err(StateRefusal::Expired);
    }

    let mut elicited = BTreeMap::new();
    for (name, asked) in &sealed.asked {
        let Some(response) = responses.and_then(|responses| responses.get(name)) else {
            continue;
        };
        let Ok(result) = serde_json::from_value::<ElicitResult>(response.clone()) else {
            continue;
        };
        let answer = match (result.action, asked) {
            (ElicitationAction::Decline, _) => Elicited::Declined,
            (ElicitationAction::Cancel, _) => Elicited::Cancelled,
            (ElicitationAction::Accept, Asked::Url) => Elicited::Accepted(Map::new()),
            (ElicitationAction::Accept, Asked::Form { schema }) => {
                let Some(Value::Object(content)) = result.content else {
                    continue;
                };
                let conforms = jsonschema::validator_for(schema)
                    .is_ok_and(|validator| validator.is_valid(&Value::Object(content.clone())));
                if !conforms {
                    continue;
                }
                Elicited::Accepted(content)
            }
            // An action a later revision adds is one this server cannot act
            // on, so it reads as no answer and the tool asks again.
            _ => continue,
        };
        elicited.insert(name.clone(), answer);
    }

    Ok(Answers {
        elicited,
        state: sealed.state,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{Map, Value, json};
    use uuid::Uuid;

    use super::{
        AskFailure, Elicitation, ElicitationMode, Elicited, InputRequests, Origin, StateRefusal,
        read_answers,
    };
    use crate::auth::secret_box::SecretKey;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(object) => object,
            _ => unreachable!("the tests pass objects"),
        }
    }

    fn confirm() -> InputRequests {
        InputRequests::new()
            .elicit(
                "confirm",
                Elicitation::form(
                    "Re-run it?",
                    json!({
                        "type": "object",
                        "properties": { "note": { "type": "string" } },
                        "required": ["note"],
                    }),
                ),
            )
            .state(json!({ "entry": 7 }))
    }

    #[test]
    fn a_retry_reads_its_answers_and_its_state_back() {
        let key = SecretKey::generate();
        let grant = Uuid::new_v4();
        let arguments = object(json!({ "entry": "7", "nested": { "b": 1, "a": 2 } }));
        let origin = Origin {
            grant,
            tool: "rerun",
            arguments: &arguments,
        };
        let result = confirm()
            .into_result(&key, &origin, |_mode| true)
            .expect("a form the client supports is sent");
        let rendered = serde_json::to_value(&result).expect("a result serializes");
        assert_eq!(rendered["resultType"], "input_required");
        assert_eq!(
            rendered["inputRequests"]["confirm"]["method"],
            "elicitation/create"
        );
        assert_eq!(
            rendered["inputRequests"]["confirm"]["params"]["mode"],
            "form"
        );
        let sealed = result.request_state.expect("the state is sealed");

        // The client writes the arguments' keys in another order.
        let reordered = object(json!({ "nested": { "a": 2, "b": 1 }, "entry": "7" }));
        let retry = Origin {
            grant,
            tool: "rerun",
            arguments: &reordered,
        };
        let responses: BTreeMap<String, Value> = BTreeMap::from([
            (
                "confirm".to_owned(),
                json!({ "action": "accept", "content": { "note": "go" } }),
            ),
            ("never_asked".to_owned(), json!({ "action": "accept" })),
        ]);
        let answers =
            read_answers(&key, &retry, &sealed, Some(&responses)).expect("the state opens");

        assert_eq!(answers.state, Some(json!({ "entry": 7 })));
        assert_eq!(
            answers.elicited.get("confirm"),
            Some(&Elicited::Accepted(arguments_note("go"))),
        );
        assert!(!answers.elicited.contains_key("never_asked"));
    }

    fn arguments_note(note: &str) -> Map<String, Value> {
        object(json!({ "note": note }))
    }

    #[test]
    fn a_state_is_held_to_its_grant_tool_and_arguments() {
        let key = SecretKey::generate();
        let grant = Uuid::new_v4();
        let original = object(json!({ "entry": "7" }));
        let origin = Origin {
            grant,
            tool: "rerun",
            arguments: &original,
        };
        let sealed = confirm()
            .into_result(&key, &origin, |_mode| true)
            .expect("sent")
            .request_state
            .expect("sealed");

        let another_entry = object(json!({ "entry": "8" }));
        for elsewhere in [
            Origin {
                grant: Uuid::new_v4(),
                tool: "rerun",
                arguments: &original,
            },
            Origin {
                grant,
                tool: "delete",
                arguments: &original,
            },
            Origin {
                grant,
                tool: "rerun",
                arguments: &another_entry,
            },
        ] {
            assert_eq!(
                read_answers(&key, &elsewhere, &sealed, None).map(|_answers| ()),
                Err(StateRefusal::Elsewhere),
            );
        }

        // One character of the ciphertext changed to another: the middle one,
        // which carries whole bytes, unlike a trailing character whose low
        // bits base64 may ignore.
        let middle = sealed.len() / 2;
        let replacement = if sealed.as_bytes()[middle] == b'A' {
            "B"
        } else {
            "A"
        };
        let mut tampered = sealed.clone();
        tampered.replace_range(middle..=middle, replacement);
        assert_eq!(
            read_answers(&key, &origin, &tampered, None).map(|_answers| ()),
            Err(StateRefusal::Unreadable),
        );
        assert_eq!(
            read_answers(&SecretKey::generate(), &origin, &sealed, None).map(|_answers| ()),
            Err(StateRefusal::Unreadable),
            "another deployment's key opens nothing",
        );
    }

    #[test]
    fn a_form_answer_that_breaks_its_schema_is_unanswered() {
        let key = SecretKey::generate();
        let arguments = object(json!({}));
        let origin = Origin {
            grant: Uuid::new_v4(),
            tool: "rerun",
            arguments: &arguments,
        };
        let sealed = confirm()
            .into_result(&key, &origin, |_mode| true)
            .expect("sent")
            .request_state
            .expect("sealed");

        let wrong: BTreeMap<String, Value> = BTreeMap::from([(
            "confirm".to_owned(),
            json!({ "action": "accept", "content": { "note": 3 } }),
        )]);
        let answers = read_answers(&key, &origin, &sealed, Some(&wrong)).expect("opens");
        assert!(answers.elicited.is_empty(), "{:?}", answers.elicited);

        let declined: BTreeMap<String, Value> =
            BTreeMap::from([("confirm".to_owned(), json!({ "action": "decline" }))]);
        let answers = read_answers(&key, &origin, &sealed, Some(&declined)).expect("opens");
        assert_eq!(answers.elicited.get("confirm"), Some(&Elicited::Declined));
    }

    #[test]
    fn nothing_is_asked_in_a_mode_the_client_did_not_declare() {
        let key = SecretKey::generate();
        let arguments = object(json!({}));
        let origin = Origin {
            grant: Uuid::new_v4(),
            tool: "connect",
            arguments: &arguments,
        };
        let page = InputRequests::new().elicit(
            "key",
            Elicitation::url("Add your key.", "https://app.example.com/keys"),
        );

        assert_eq!(
            page.clone()
                .into_result(&key, &origin, |mode| mode == ElicitationMode::Form)
                .map(|_result| ()),
            Err(AskFailure::Undeclared("key".to_owned())),
        );
        let sent = page
            .into_result(&key, &origin, |mode| mode == ElicitationMode::Url)
            .expect("a client declaring URL mode is asked");
        let rendered = serde_json::to_value(&sent).expect("serializes");
        assert_eq!(rendered["inputRequests"]["key"]["params"]["mode"], "url");
        assert!(
            rendered["inputRequests"]["key"]["params"]["elicitationId"].is_string(),
            "{rendered}",
        );

        assert_eq!(
            InputRequests::new()
                .into_result(&key, &origin, |_mode| true)
                .map(|_result| ()),
            Err(AskFailure::Empty),
        );
        assert_eq!(
            InputRequests::new()
                .elicit(
                    "nested",
                    Elicitation::form("Pick", json!({ "type": "array" }))
                )
                .into_result(&key, &origin, |_mode| true)
                .map(|_result| ()),
            Err(AskFailure::Schema("nested".to_owned())),
        );
    }
}
